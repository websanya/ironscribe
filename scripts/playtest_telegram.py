"""Loopback Bot API transport for the isolated Telegram playtest."""
from contextlib import contextmanager
from email import policy
from email.parser import BytesParser
from html import escape, unescape
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import re
from threading import Lock, Thread
from urllib.parse import urlsplit


BOT = {"id": 123, "is_bot": True, "first_name": "Ironscribe", "username": "ironscribe_playtest_bot"}
CHAT = -777001
MEDIA = {b"\xff\xd8\xff": "jpg", b"\x89PNG\r\n\x1a\n": "png"}


def player(user):
    return {"id": user, "is_bot": False, "first_name": f"Игрок {user}"}


def chat(chat_id):
    if chat_id < 0:
        return {"id": chat_id, "type": "supergroup", "title": "Плейтест"}
    return {"id": chat_id, "type": "private", "first_name": player(chat_id)["first_name"]}


class Transcript:
    def __init__(self, directory):
        self.directory = directory
        self.lock = Lock()
        self.events = []
        self.messages = {}
        self.callbacks = {}

    def add(self, method, data, **extra):
        self.events.append({"method": method, "data": data, **extra})

    def receive(self, data):
        if "callback_query" in data:
            query = data["callback_query"]
            self.callbacks[query["id"]] = query
            self.add("click", {"text": data["label"]}, message=query["message"],
                     audience=query["from"]["id"])
            return query
        message = {**data["message"], "message_id": 1 + len(self.events)}
        self.add("player", {}, message=message)
        self.messages[message["message_id"]] = message
        return message

    def apply(self, method, data):
        callback = self.callbacks.get(data.get("callback_query_id"), {})
        origin = callback.get("message", {})
        ephemeral = (data.get("ephemeral_message_parameters") or {})
        if ephemeral:
            callback = self.callbacks.get(ephemeral.get("callback_query_id"), callback)
            origin = callback.get("message", origin)
        chat_id = int(data.get("chat_id") or origin.get("chat", {}).get("id", CHAT))
        audience = (ephemeral.get("receiver_user_id") or data.get("receiver_user_id")
                    or callback.get("from", {}).get("id") or (chat_id if chat_id > 0 else None))
        mid = data.get("ephemeral_message_id") or data.get("message_id")
        mid = int(mid) if mid is not None else None
        previous = self.messages.get(mid)
        if method in {"sendMessage", "sendPhoto", "sendEphemeralMessage"}:
            reply_id = (data.get("reply_parameters") or {}).get("message_id")
            message = {"message_id": 1 + len(self.events), "date": 1700000000,
                       "chat": chat(chat_id), "from": BOT}
            if reply_id in self.messages:
                message["reply_to_message"] = {
                    key: value for key, value in self.messages[reply_id].items()
                    if key != "reply_to_message"
                }
            if audience:
                message["playtest_audience"] = audience
            self.update_message(message, data)
            self.messages[message["message_id"]] = message.copy()
            self.add(method, data, message=message, audience=audience)
            if ephemeral:
                return {"message_id": 0, "ephemeral_message_id": message["message_id"],
                        "receiver_user": player(audience)}
            return message
        if method.startswith("edit"):
            if not previous or not previous.get("from", {}).get("is_bot"):
                raise ValueError("message can't be edited")
            message = previous.copy()
            self.update_message(message, data)
            if "reply_markup" not in data:
                message.pop("reply_markup", None)
            self.messages[mid] = message
            self.add(method, data, message=message, audience=audience)
            return True if "Ephemeral" in method else message
        if method.startswith("delete"):
            for message_id in data.get("message_ids", [mid]):
                self.messages.pop(message_id, None)
        if method == "getChatMember":
            return {"status": "member", "user": player(data["user_id"])}
        if method == "getMe":
            return {**BOT, "can_join_groups": True, "can_read_all_group_messages": False,
                    "supports_inline_queries": False, "has_main_web_app": False}
        self.add(method, data, audience=audience, **({"message": origin} if origin else {}))
        return True

    @staticmethod
    def update_message(message, data):
        media = data.get("media", {})
        for key in ("text", "caption", "parse_mode", "reply_markup", "photo"):
            if key in data or key in media:
                message[key] = media.get(key, data.get(key))
        if "photo" in data or media.get("type") == "photo":
            message.pop("text", None)
            message["photo"] = [{"file_id": "playtest-photo", "file_unique_id": "playtest-photo",
                                 "width": 1, "height": 1}]


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        if self.path != "/messages":
            self.send_error(404)
            return
        with self.server.transcript.lock:
            self.respond(list(self.server.transcript.messages.values()))

    def do_POST(self):
        path = urlsplit(self.path).path
        with self.server.transcript.lock:
            data = self.read_payload()
            if path == "/receive":
                self.respond(self.server.transcript.receive(data))
            elif path.startswith("/bot123:playtest/"):
                method = path.rsplit("/", 1)[-1]
                method = method[:1].lower() + method[1:]
                try:
                    self.respond({"ok": True, "result": self.server.transcript.apply(method, data)})
                except ValueError as error:
                    self.server.transcript.add(method, {}, error=str(error))
                    self.respond({"ok": False, "error_code": 400, "description": str(error)})
            else:
                self.send_error(404)

    def read_payload(self):
        content_type = self.headers["Content-Type"]
        body = self.rfile.read(int(self.headers["Content-Length"]))
        if not content_type.startswith("multipart/"):
            return json.loads(body)
        fields = BytesParser(policy=policy.default).parsebytes(
            b"Content-Type: " + content_type.encode() + b"\r\n\r\n" + body)
        data = {}
        for part in fields.iter_parts():
            name = part.get_param("name", header="content-disposition")
            if part.get_filename():
                content = part.get_payload(decode=True)
                ext = next((ext for magic, ext in MEDIA.items() if content.startswith(magic)), None)
                if ext:
                    asset = f"assets/telegram-{len(self.server.transcript.events)}.{ext}"
                    destination = self.server.transcript.directory / asset
                    destination.parent.mkdir(exist_ok=True)
                    destination.write_bytes(content)
                    data["asset"] = asset
            else:
                charset = part.get_content_charset() or "utf-8"
                value = part.get_payload(decode=True).decode(charset)
                if name in {"media", "reply_markup", "reply_parameters", "ephemeral_message_parameters"}:
                    value = json.loads(value)
                data[name] = value
        return data

    def respond(self, value):
        body = json.dumps(value, ensure_ascii=False).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@contextmanager
def record_telegram(directory):
    transcript = Transcript(directory)
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.transcript = transcript
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{server.server_port}", transcript.events
        finally:
            server.shutdown()
            thread.join()


# Telegram uses a small HTML dialect. Preserve known formatting without importing arbitrary HTML.
_TAGS = r"(?:b|strong|i|em|u|ins|s|strike|del|code|pre|blockquote|tg-spoiler)"
def telegram_text(value, parse_mode):
    if not parse_mode or parse_mode.upper() != "HTML":
        return escape(value)
    parts = re.split(rf"(</?{_TAGS}>)", value)
    safe = "".join(part if index % 2 else escape(unescape(part))
                   for index, part in enumerate(parts))
    return safe.replace("<tg-spoiler>", '<details class="spoiler"><summary>Спойлер</summary>').replace(
        "</tg-spoiler>", "</details>")


def render_telegram(events, players):
    def render_message(message, asset, prefix, messages):
        sender = message.get("from", {})
        name = sender.get("first_name", BOT["first_name"])
        value = message.get("text") or message.get("caption") or ""
        note = telegram_text(value, message.get("parse_mode"))
        photo = f'<img alt="Иллюстрация" src="{escape(asset)}">' if re.fullmatch(
            r"assets/telegram-\d+\.(jpg|png|webp)", asset) else ""
        keys = (message.get("reply_markup") or {}).get("inline_keyboard", [])
        buttons = "".join("<div>" + " ".join(
            f'<kbd data-style="{escape(button.get("style", ""))}"'
            f'{" aria-disabled=true" if button.get("is_disabled") else ""}>'
            f'{escape(button["text"])}</kbd>' for button in row) + "</div>" for row in keys)
        reply_id = message.get("reply_to_message", {}).get("message_id")
        reply = f' · <a href="#{prefix}-{reply_id}">Ответ на №{reply_id}</a>' if reply_id in messages else ""
        style = " telegram-player" if sender and not sender.get("is_bot") else ""
        return (f'<article class="telegram-message{style}" id="{prefix}-{message["message_id"]}">'
                f'<small>{escape(name)}{reply}</small>{photo}<p>{note}</p>{buttons}</article>')

    def render_view(user):
        messages = {}
        groups = [("До первого действия", {})]
        for event in events:
            if event.get("error"):
                continue
            method, data = event["method"], event["data"]
            message = event.get("message", {})
            audience = event.get("audience")
            visible = audience in (None, user)
            if method == "player":
                groups.append((message.get("text", ""), {}))
            elif method == "click":
                action = data["text"] if visible else f"Нажатие игрока {audience}"
                groups.append((action, {}))
            if not visible:
                continue
            changes = groups[-1][1]
            mid = message.get("message_id")
            if method in {"player", "sendMessage", "sendPhoto", "sendEphemeralMessage"} and mid:
                messages[mid] = (message, data.get("asset", ""))
                changes[mid] = "Сообщение"
            elif method.startswith("edit") and mid in messages:
                messages[mid] = (message, data.get("asset", messages[mid][1]))
                changes.setdefault(mid, "Обновление сообщения")
            elif method.startswith("delete"):
                ids = data.get("message_ids", [data.get("message_id") or data.get("ephemeral_message_id")])
                for deleted in ids:
                    if deleted in messages:
                        del messages[deleted]
                        changes[deleted] = "Сообщение удалено"

        prefix = f"telegram-{user or 'public'}"
        chat_html = "".join(render_message(message, asset, prefix, messages)
                            for message, asset in messages.values())
        actions = []
        for label, changes in groups:
            if not changes:
                continue
            links = "".join(f'<li><a href="#{prefix}-{mid}">{caption} №{mid}</a></li>'
                            if mid in messages else f"<li>{caption} №{mid}</li>"
                            for mid, caption in changes.items())
            actions.append(f'<li>{escape(label)}<ul>{links}</ul></li>')
        return chat_html + '<details><summary>По действиям</summary><ol>' + "".join(actions) + "</ol></details>"

    views = [(None, "Общий чат"), *((i, f"Игрок {i}") for i in range(1, players + 1))]
    return "".join(
        f'<details{" open" if user is None or players == 1 else ""}><summary>{label}</summary>' +
        render_view(user) + "</details>"
        for user, label in views if players > 1 or user is not None)
