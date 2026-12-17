"""[WB-*] work-board.py: 현재 작업·해야 할 일 절, 변경 감지, 실패 격리. 실제 GitLab·Herdr·큐 서버 없음."""
import importlib.util
import json
import os
import stat
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
FAKE_CLI = """#!/usr/bin/env python3
import json, os, sys
root = os.environ["WB_FIXTURE"]
with open(os.path.join(root, "calls.jsonl"), "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\\n")
data = json.load(open(os.path.join(root, "board.json")))
if data.get("fail"):
    print(json.dumps({"ok": False, "error": data["fail"]}), file=sys.stderr); sys.exit(2)
if sys.argv[1] == "board" and "--since-json" in sys.argv:
    since = json.loads(sys.argv[sys.argv.index("--since-json") + 1])
    if since == data["cursor"]:
        print(json.dumps({"ok": True, "result": {"changed": False, "cursor": since}})); sys.exit(0)
print(json.dumps({"ok": True, "result": data if sys.argv[1] == "board" else {"id": 1}}))
"""


def board(**override):
    value = {"changed": True, "cursor": {"todo_ev": 3, "tasks_sig": "a", "results_sig": "b", "ctx_sig": "c"},
             "tasks": [{"id": 7, "title": "작업 보드 개선", "status_label": "진행 중", "stage": "구현",
                        "primary_progress": {"source": "todos", "percent": 50, "label": "1/2"},
                        "todo_progress": {"done": 1, "total": 2, "percent": 50, "complete": False},
                        "flags": [], "latest_result": {"summary": "P1 완료"},
                        "todos": [{"id": 11, "title": "API", "status": "done", "memo": "끝"},
                                  {"id": 12, "title": "TUI", "status": "open", "memo": None}]}],
             "health": [{"name": "task-queue", "status": "ok", "detail": "1건"}], "events": []}
    value.update(override)
    return value


class WorkBoardTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        cli = self.root / "vibe-agent-workspace"
        cli.write_text(FAKE_CLI)
        cli.chmod(cli.stat().st_mode | stat.S_IEXEC)
        (self.root / "HANDOFF.md").write_text("<!-- board:start -->\n목표: 시험\n<!-- board:end -->\n")
        self.write(board())
        env = {"HOME": str(self.root), "WB_FIXTURE": str(self.root), "WORK_BOARD_WORKSPACE": str(cli),
               "WORK_BOARD_HANDOFF": str(self.root / "HANDOFF.md")}
        patcher = patch.dict(os.environ, env)
        patcher.start()
        self.addCleanup(patcher.stop)
        spec = importlib.util.spec_from_file_location("work_board_ui", ROOT / "bin/work-board.py")
        self.wb = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(self.wb)
        self.notified = []
        for name, value in (("collect_mrs", lambda state: ["(MR 고정)"]), ("collect_agents", lambda state: ["(탭 고정)"])):
            p = patch.object(self.wb, name, value)
            p.start()
            self.addCleanup(p.stop)
        real_run = self.wb.subprocess.run

        def run(cmd, *a, **k):
            if cmd[:2] == ["herdr", "notification"]:
                self.notified.append(cmd)
                return None
            return real_run(cmd, *a, **k)
        p = patch.object(self.wb.subprocess, "run", side_effect=run)
        p.start()
        self.addCleanup(p.stop)

    def write(self, value):
        (self.root / "board.json").write_text(json.dumps(value, ensure_ascii=False))

    def calls(self):
        path = self.root / "calls.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def test_WB_01_section_lists_task_todos_memo_and_result(self):
        text, _ = self.wb.render()
        section = text.split("[현재 작업 · 해야 할 일]")[1].split("[보드 · HANDOFF]")[0]
        self.assertIn("#7 작업 보드 개선 · 진행 중 · 구현 · 1/2", section)
        self.assertIn("☑  11 API — 끝", section)
        self.assertIn("☐  12 TUI", section)
        self.assertIn("결과: P1 완료", section)
        self.assertIn("(MR 고정)", text)
        self.assertIn("목표: 시험", text)
        state = json.loads((self.root / ".cache/work-board/state.json").read_text())
        self.assertEqual(state["board_cursor"]["todo_ev"], 3)
        self.assertEqual(state["todo:7.12"], "open")

    def test_WB_02_cli_failure_only_drops_the_section(self):
        self.write({"fail": "queue_result_unknown"})
        text, _ = self.wb.render()
        self.assertIn("(작업 보드 조회 실패: queue_result_unknown)", text)
        self.assertIn("(MR 고정)", text)
        self.assertIn("목표: 시험", text)

    def test_WB_03_since_cursor_skips_unchanged_board(self):
        self.wb.render()
        self.assertIsNone(self.wb.board_changed())
        self.assertIn("--since-json", self.calls()[-1])
        moved = board(cursor={"todo_ev": 4, "tasks_sig": "a", "results_sig": "b", "ctx_sig": "c"})
        self.write(moved)
        self.assertEqual(self.wb.board_changed()["cursor"]["todo_ev"], 4)

    def test_WB_04_todo_change_and_checklist_complete_notify(self):
        self.wb.render()
        done = board()
        done["tasks"][0]["todos"][1]["status"] = "done"
        done["tasks"][0]["todo_progress"]["complete"] = True
        done["tasks"][0]["flags"] = ["체크리스트 완료 — 단계 확인 필요"]
        self.write(done)
        text, _ = self.wb.render(cache={"mrs": [], "agents": [], "keys": {}})
        self.assertIn("todo:7.12 open → done", text)
        self.assertIn("checklist:7 체크리스트 완료 — 단계 확인 필요", text)
        self.assertEqual(len(self.notified), 1)

    def test_WB_05_cached_refresh_does_not_recollect_gitlab(self):
        _, cache = self.wb.render()
        with patch.object(self.wb, "collect_mrs", side_effect=AssertionError("GitLab 재조회")):
            text, _ = self.wb.render(cache, board())
        self.assertIn("(MR 고정)", text)


if __name__ == "__main__":
    unittest.main()
