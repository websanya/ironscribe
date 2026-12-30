"""Deterministic responses for a loopback-only starter playtest."""
from collections import deque
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from threading import Thread
from time import sleep


class Fixture(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path.endswith("/images/generations"):
            self.server.images_generated = getattr(self.server, "images_generated", 0) + 1
            tiny_png_b64 = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=="
            body = json.dumps({"data": [{"b64_json": tiny_png_b64}]}).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        tools = {item["function"]["name"] for item in request.get("tools", [])}
        last = request["messages"][-1]
        message = {"role": "assistant", "content": "Герои идут дальше. <script>test</script>"}
        call = None
        if self.headers.get("Authorization") == "Bearer reject-fixture":
            body = json.dumps({"error": {"message": f"Fixture отклонила запрос: {self.headers.get('Authorization')}"}}).encode()
            self.send_response(401)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        if last["role"] == "tool":
            pass
        elif "answer_question" in tools and ("?" in last["content"] or "propose_stakes" not in tools):
            self.server.story = deque([
                ("advance_scene", {"to": "west-arch"}), ("advance_scene", {"to": "finale"}),
                ("finish_campaign", {"outcome": "victory", "summary": "Партия победила."}),
                ("advance_scene", {"to": "act2-finale"}),
                ("finish_campaign", {"outcome": "victory", "summary": "Партия победила."}),
                ("advance_scene", {"to": "act3-finale"}),
                ("finish_campaign", {"outcome": "victory", "summary": "Партия победила."}),
            ])
            call = ("answer_question", {"answer": "У двери видны следы."})
        elif "propose_stakes" in tools:
            call = ("propose_stakes", {"understood_intent": "Продвинуться", "dc": None,
                                       "failure_cost": "", "safe_fallback": ""})
        elif "advance_scene" in tools:
            call = self.server.story.popleft()
            if self.server.delay_resolution:
                self.server.delay_resolution = False
                sleep(2.8)
        if call:
            name, args = call
            message = {"role": "assistant", "content": None, "tool_calls": [
                {"id": "test-call", "type": "function",
                 "function": {"name": name, "arguments": json.dumps(args)}},
            ]}
        body = json.dumps({"choices": [{"message": message, "finish_reason": "stop"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


@contextmanager
def fixture_settings(delay_resolution=False):
    with ThreadingHTTPServer(("127.0.0.1", 0), Fixture) as server:
        server.delay_resolution = delay_resolution
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield {
                "LLM_BASE_URL": f"http://127.0.0.1:{server.server_port}/v1",
                "LLM_API_KEY": "fixture",
                "LLM_MODEL_DM": "fixture-model",
                "LLM_MODEL_IMAGE": "fixture-image",
                "LLM_ALLOW_PRIVATE_URLS": "true",
            }
        finally:
            server.shutdown()
            thread.join()
