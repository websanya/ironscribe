#!/usr/bin/env python3
"""Verify the playtest CLI against a loopback-only OpenAI-compatible fixture."""

import json
from pathlib import Path
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

from playtest_fixture import fixture_settings
from playtest_telegram import render_telegram

PLAYTEST = Path(__file__).with_name("playtest.py")


class PlaytestCli(unittest.TestCase):
    def test_campaigns_and_reports(self):
        smoke = Path(__file__).with_name("smoke-llm.sh").read_text(encoding="utf-8")
        self.assertIn("python3", smoke)
        main = runpy.run_path(str(PLAYTEST))["main"]
        namespace = main.__globals__
        driver = namespace["build_driver"]()
        with tempfile.TemporaryDirectory() as temporary, fixture_settings() as settings:
            args = ["--campaign", "oneshot,evening,saga", "--players", "3",
                    "--resolve", "deadline", "--window", "15m", "--timeout", "45"]
            with patch.dict(namespace, ROOT=Path(temporary), local_settings=lambda: settings,
                            build_driver=lambda: driver), patch.object(sys, "argv", [str(PLAYTEST), *args]):
                self.assertEqual(main(), 0)
            batch, = (Path(temporary) / ".dev-data/playtests").iterdir()
            (batch / "index.html").unlink()
            with patch.object(sys, "argv", [str(PLAYTEST), "--render", str(batch)]):
                self.assertEqual(main(), 0)
            self.assertTrue((batch / "index.html").is_file())
            for mode, acts in namespace["CAMPAIGNS"].items():
                folder = batch / mode
                run = json.loads((folder / "run.json").read_text(encoding="utf-8"))
                finish, = (entry for entry in run["entries"] if entry["kind"] == "finish")
                self.assertEqual((finish["outcome"], finish["act"]), ("victory", acts))
                next_acts = [entry["next_act"] for entry in run["entries"]
                             if entry["kind"] == "resolution" and entry.get("next_act")]
                self.assertEqual(next_acts, list(range(2, acts + 1)))
                html = (folder / "report.html").read_text(encoding="utf-8")
                self.assertNotIn("<script>", html)
                telegram = run["telegram"]
                self.assertIn("Общий чат", html)
                self.assertIn("У двери видны следы.", html)
                self.assertIn("Подробности", html)
                self.assertTrue((folder / "assets/tavern.png").read_bytes().startswith(b"\x89PNG"))
                self.assertTrue(any("Подтвердить действие" in event["data"].get("text", "")
                                    for event in telegram if event["method"] == "click"))
                self.assertTrue(any(event["method"] == "setMessageReaction" for event in telegram))
                self.assertNotIn("setMessageReaction", html)
                covers = [event["data"]["asset"] for event in telegram
                          if event["method"] == "editMessageMedia" and "asset" in event["data"]]
                self.assertTrue(covers)
                self.assertTrue(all((folder / cover).is_file() and cover in html for cover in covers))
                self.assertNotIn("�", html)
                if mode == "oneshot":
                    cover_edit = next(event for event in telegram if event["method"] == "editMessageMedia")
                    edited = cover_edit["message"]
                    self.assertIn("Пропали ученики гильдии.", edited["caption"])
                    keyboard = edited["reply_markup"]["inline_keyboard"]
                    self.assertIn("Воин", [button["text"] for row in keyboard for button in row])
                self.assertTrue(any(event.get("audience") and "ephemeral_message_parameters" in event["data"]
                                    for event in telegram))
                self.assertTrue(any(event.get("message", {}).get("reply_to_message") for event in telegram))
            from playtest_telegram import telegram_text
            self.assertEqual(telegram_text("&lt;b&gt;a&lt;/b&gt;<b>b</b>", "HTML"),
                             "&lt;b&gt;a&lt;/b&gt;<b>b</b>")
            run_mode = namespace["run_mode"]

            def reject_first(driver, folder, args, mode, credentials):
                if mode == "oneshot":
                    credentials = {**credentials, "LLM_API_KEY": "reject-fixture"}
                return run_mode(driver, folder, args, mode, credentials)

            with patch.dict(namespace, ROOT=Path(temporary), local_settings=lambda: settings,
                            build_driver=lambda: driver, run_mode=reject_first), patch.object(
                                sys, "argv", [str(PLAYTEST), "--campaign", "oneshot,evening", "--timeout", "45"]
                            ):
                self.assertEqual(main(), 1)
            partial, = (path for path in batch.parent.iterdir() if path != batch)
            report = json.loads((partial / "oneshot/run.json").read_text(encoding="utf-8"))
            self.assertTrue(report["error"])
            self.assertNotIn("reject-fixture", json.dumps(report["telegram"]))
            self.assertTrue(any(entry["kind"] == "window" for entry in report["entries"]))
            self.assertNotIn("reject-fixture", json.dumps(report))
            self.assertNotIn("reject-fixture", (partial / "oneshot/report.html").read_text(encoding="utf-8"))
            self.assertNotIn("reject-fixture", (partial / "oneshot/report.md").read_text(encoding="utf-8"))
            self.assertTrue((partial / "index.html").is_file())
            other = json.loads((partial / "evening/run.json").read_text(encoding="utf-8"))
            self.assertIsNone(other["error"])

    def test_public_responses_are_grouped_by_click_without_showing_private_actions(self):
        events = [
            {"method": "player", "data": {}, "message": {"message_id": 1, "text": "Осмотреть выход"}},
            {"method": "click", "audience": 1, "data": {"text": "Выбрать мост"}},
            {"method": "answerCallbackQuery", "audience": 1, "data": {"text": "Голос учтён"}},
            {"method": "sendMessage", "data": {}, "message": {"message_id": 2, "text": "Маршрут выбран"}},
            {"method": "click", "audience": 2, "data": {"text": "Подробности"}},
            {"method": "answerCallbackQuery", "audience": 2, "data": {"text": "Личный ответ"}},
        ]
        html = render_telegram(events, 2)
        public, players = html.split("<summary>Игрок 1</summary>", 1)
        first_player, second_player = players.split("<summary>Игрок 2</summary>", 1)
        chat, actions = public.split("<summary>По действиям</summary>", 1)
        self.assertIn("Осмотреть выход", chat)
        self.assertEqual(chat.count("Маршрут выбран"), 1)
        self.assertIn('Нажатие игрока 1<ul><li><a href="#telegram-public-2">', actions)
        self.assertNotIn("Выбрать мост", public)
        self.assertNotIn("Голос учтён", public)
        self.assertNotIn("Нажатие игрока 2", public)
        self.assertIn("Выбрать мост<ul>", first_player)
        self.assertNotIn("Голос учтён", first_player)
        self.assertNotIn("Выбрать мост", second_player)
        self.assertNotIn("Личный ответ", second_player)

    def test_chat_keeps_one_card_per_message_with_latest_content(self):
        first = {"message_id": 1, "text": "Старая подпись"}
        second = {"message_id": 2, "text": "Следующее сообщение"}
        temporary = {"message_id": 3, "text": "Подождите"}
        media = {"message_id": 1, "caption": "Подпись с обложкой"}
        keyboard = {"inline_keyboard": [[{"text": "Продолжить"}]]}
        events = [
            {"method": "sendMessage", "data": {}, "message": first},
            {"method": "sendMessage", "data": {}, "message": second},
            {"method": "sendMessage", "data": {}, "message": temporary},
            {"method": "editMessageMedia", "data": {"asset": "assets/telegram-4.png"}, "message": media},
            {"method": "editMessageReplyMarkup", "data": {}, "message": {**media, "reply_markup": keyboard}},
            {"method": "answerCallbackQuery", "data": {"text": "Готово"}, "message": media},
            {"method": "deleteMessage", "data": {"message_id": 3}},
        ]
        html = render_telegram(events, 1)
        chat, actions = html.split("<summary>По действиям</summary>", 1)
        self.assertEqual(chat.count('<article class="telegram-message'), 2)
        self.assertEqual(chat.count("Подпись с обложкой"), 1)
        self.assertLess(chat.index("Подпись с обложкой"), chat.index("Следующее сообщение"))
        self.assertIn('src="assets/telegram-4.png"', chat)
        self.assertEqual(chat.count("Продолжить"), 1)
        self.assertNotIn("Старая подпись", html)
        self.assertNotIn("Подождите", html)
        self.assertNotIn("Готово", html)
        self.assertIn("Сообщение удалено №3", actions)

    def test_solo_fixture_preserves_transient_messages(self):
        main = runpy.run_path(str(PLAYTEST))["main"]
        namespace = main.__globals__
        driver = namespace["build_driver"]()
        with tempfile.TemporaryDirectory() as temporary, fixture_settings(delay_resolution=True) as settings:
            folder = Path(temporary) / "solo"
            with patch.object(sys, "argv", [str(PLAYTEST), "--players", "1", "--window", "15m"]):
                args = namespace["parse_args"]()
            data = namespace["run_mode"](driver, folder, args, "oneshot", settings)
            self.assertIsNone(data["error"])
            sent, = (e["message"]["message_id"] for e in data["telegram"]
                     if e["method"] == "sendMessage" and "Мастер подводит итог" in e["data"].get("text", ""))
            self.assertTrue(any(e["method"] == "deleteMessage" and e["data"]["message_id"] == sent
                                for e in data["telegram"]))
            namespace["render_run"](folder, data)
            html = (folder / "report.html").read_text(encoding="utf-8")
            self.assertNotIn("Мастер подводит итог", html)
            self.assertIn(f"Сообщение удалено №{sent}", html)



if __name__ == "__main__":
    unittest.main()
