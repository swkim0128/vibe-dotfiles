"""Isolated PTY contract for the installed-style bar, with no live Herdr or queue."""
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
BINARY = os.environ.get("HERDR_TEST_BINARY")
SGR = re.compile(rb"\x1b\[[0-9;]*m")


class PaintedRows:
    """Keep the rows untouched by a differential PTY repaint."""
    def __init__(self, fd):
        self.fd = fd
        self.pending = b""
        self.rows = {}

    def until(self, marker, timeout=5):
        end = time.monotonic() + timeout
        while marker not in "\n".join(self.rows.values()):
            remaining = end - time.monotonic()
            if remaining <= 0:
                raise AssertionError(f"missing PTY marker {marker}")
            if b"\x1b[?2026l" not in self.pending:
                if not select.select([self.fd], [], [], remaining)[0]:
                    raise AssertionError(f"missing PTY marker {marker}")
                part = os.read(self.fd, 65536)
                if not part:
                    raise AssertionError(f"PTY closed before {marker}")
                self.pending += part
                continue
            frame, self.pending = self.pending.split(b"\x1b[?2026l", 1)
            fields = re.split(r"\x1b\[(\d+);1H", frame.decode())
            for number, line in zip(fields[1::2], fields[2::2]):
                self.rows[int(number)] = re.sub(r"\x1b\[[?0-9;]*[A-Za-z]", "", line)

    def move(self, key, selected):
        os.write(self.fd, key.encode())
        self.until(f"▶ #{selected} ")

    def detail(self):
        return "\n".join(line.partition("│")[2].rstrip() for _, line in sorted(self.rows.items()))


@unittest.skipUnless(BINARY, "set HERDR_TEST_BINARY to the acceptance build")
class IndependentBar(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir="/tmp", prefix="bar-")
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name)
        self.link = self.home / ".config/herdr/vibe-herdr"
        self.link.parent.mkdir(parents=True)
        self.install("first")
        shim = self.home / ".local/share/mise/shims/python3"
        shim.parent.mkdir(parents=True)
        shim.symlink_to(sys.executable)
        cli = self.home / "vibe-agent-workspace"
        cli.write_text("#!" + sys.executable + "\n" + r'''
import sys, json, os
from pathlib import Path
root = Path(os.environ["HOME"])
with (root / "calls").open("a") as output:
    print(" ".join(sys.argv[1:]), file=output)
if sys.argv[1:] == ["queue-list", "--all", "--json"]:
    print((root / "fixture").read_text())
elif sys.argv[1:3] == ["results", "by-task"]:
    print(json.dumps({"result":{"items":{"92":[{"summary":"결과확인"}]}}}))
elif sys.argv[1:3] == ["todo", "list"]:
    print(json.dumps({"ok":True,"result":{"items":{"92":{"todos":[{"id":1,"title":"할일항목","status":"open","memo":"메모본문"}],
        "todo_progress":{"done":0,"total":1,"percent":0,"complete":False}}},"cursor":1}}))
else:
    sys.exit(2)
''')
        cli.chmod(0o700)
        self.fixture = self.home / "fixture"
        self.work = dict(id=92, title="업무항목", classification="work", manual_priority="first",
                         business_status="in_progress", execution_status="queued",
                         business_current_stage={"id":"review"},
                         business_workflow={"definition_id":"local", "version":8, "stages":[
                             {"id":"draft","label":"초안"}, {"id":"review","label":"검토"}]},
                         business_stage_statuses=[{"id":"draft","status":"completed"}])
        self.populate()
        self.server = socket.socket(socket.AF_UNIX)
        self.addCleanup(self.server.close)
        self.address = self.home / "native.sock"
        self.server.bind(str(self.address))
        self.server.listen()
        self.server.settimeout(3)
        self.saved = self.address.with_suffix(f".vibe-subagents-{self.address.stat().st_ino}-hud.json")
        self.env = dict(HOME=str(self.home), PATH=str(self.home)+":/usr/bin:/bin", TERM="xterm-256color",
                        HERDR_SOCKET_PATH=str(self.address), HERDR_PANE_ID="hud", HERDR_TAB_ID="tab",
                        HERDR_WORKSPACE_ID="ws", VIBE_DASHBOARD_PORT="invalid",
                        VIBE_DASHBOARD_CONFIG=str(self.home / "bad-config"))
        (self.home / "bad-config").write_text("invalid=[")
        (self.home / ".cache/vibe").mkdir(parents=True)
        (self.home / ".cache/vibe/ace-inbox.json").write_text(json.dumps({"at":time.time()}))

    def install(self, name):
        bundle = self.home / ".local/share/herdr/custom" / name
        bundle.mkdir(mode=0o700, parents=True)
        target = bundle / "vibe-herdr"
        shutil.copyfile(BINARY, target)
        target.chmod(0o700)
        shutil.copyfile(ROOT / "herdr/hud.py", bundle / "hud.py")
        new = self.link.with_name("next")
        new.symlink_to(target)
        new.replace(self.link)

    def populate(self):
        self.fixture.write_text(json.dumps(dict(api_version="queue/v1", api_ready=True, scope="queue",
            ordering={"mode":"tree"}, items=[self.work,
                dict(id=6, classification="work", title="하위항목", parent_queue_id=92, parent_title="업무항목"),
                dict(id=4, classification="personal", title="개인항목", urgent=True)])))

    def start(self, *, height=None, **extra):
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        try:
            rows = height if height is not None else (16 if extra else 6)
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, 120, 0, 0))
            proc = subprocess.Popen([self.link, "view"], cwd=self.home, env={**self.env, **extra},
                                    stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        finally:
            os.close(slave)
        self.addCleanup(self.cleanup_pty, proc, master)
        return proc, master

    def cleanup_pty(self, proc, master):
        if proc.returncode is None:
            self.finish(proc, master)

    def finish(self, proc, master, timeout=4):
        if proc.poll() is not None:
            self.assertEqual(proc.returncode, 0)
            return
        deadline = time.monotonic() + timeout
        # The HUD can ignore q while the popup's EOF is still in transit.
        # Drain pending output so the child cannot block on a full PTY.
        retry = time.monotonic() + 0.2
        try:
            os.write(master, b"q")
            while proc.poll() is None:
                now = time.monotonic()
                if now >= deadline:
                    self.fail("isolated PTY did not exit before deadline")
                if retry is not None and now >= retry:
                    os.write(master, b"q")
                    retry = None
                if select.select([master], [], [], min(0.05, deadline - now))[0]:
                    try:
                        if os.read(master, 65536):
                            continue
                    except OSError as error:
                        if error.errno != errno.EIO:
                            raise
                    proc.wait(timeout=max(0.01, deadline - time.monotonic()))
                    break
        finally:
            # Only this test's Popen child. Never hide a timeout as success.
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait(timeout=2)
        self.assertEqual(proc.returncode, 0)

    def screen(self, fd, text, timeout=5):
        data = b""
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            if select.select([fd], [], [], max(0, end - time.monotonic()))[0]:
                part = os.read(fd, 65536)
                if not part:
                    break
                data += part
                if text.encode() in SGR.sub(b"", data):
                    return data
        self.fail(f"missing fixture marker {text}, bytes={len(data)}")

    def assert_quiet(self):
        self.assertFalse(select.select([self.server], [], [], 0)[0], "unexpected Herdr RPC")

    def calls(self):
        return (self.home / "calls").read_text().splitlines()

    def test_IND_01_public_refresh_ignores_changes_and_broken_dashboard(self):
        # Each start reads the same ordered fixture. Watch for any attempt to resolve the
        # saved pane over the socket, including while a later refresh is in flight.
        for index, case in enumerate(["absent", "stale", "working", "changed"], 1):
            with self.subTest(case=case):
                if case != "absent":
                    self.saved.write_text(json.dumps({"parent_pane":case,"view_pane":"hud"}))
                    self.saved.chmod(0o600)
                proc, fd = self.start()
                if case in ("working", "changed"):
                    self.saved.write_text(json.dumps({"view_pid":proc.pid, "view_pane":"hud", "api_url":"",
                        "parent_pane":case, "parent_session":{"value":"fixture"}, "agent_status":"working"}))
                data = self.screen(fd, "개인항목")
                self.assertLess(data.index(b"#92"), data.index(b"#4"))
                self.assertNotIn(b"#6", data)
                self.assertEqual(self.calls(), ["queue-list --all --json"] * index)
                self.assert_quiet()
                if case == "changed":
                    self.saved.write_text(json.dumps({"view_pid":proc.pid, "view_pane":"hud", "api_url":"",
                        "parent_pane":"other", "parent_session":{"value":"replacement"}}))
                    self.work["title"] = "갱신항목"
                    self.populate()
                    self.screen(fd, "갱신항목", timeout=24)
                    self.assertEqual(self.calls(), ["queue-list --all --json"] * 5)
                    self.assert_quiet()
                self.finish(proc, fd)
                if case != "absent":
                    self.assertIn("other" if case == "changed" else case, self.saved.read_text())

    def request(self, method):
        client, _ = self.server.accept()
        self.addCleanup(client.close)
        client.settimeout(2)
        request = json.loads(client.makefile("rb").readline())
        self.assertEqual(request["method"], method)
        return client, request["params"]

    def respond(self, client, result):
        client.sendall((json.dumps({"result":result})+"\n").encode())
        client.close()

    def test_IND_02_own_pane_only_and_frozen_popup(self):
        proc, fd = self.start()
        data = self.screen(fd, "개인항목")
        self.assertRegex(data, rb"\x1b\[1;38;2;[0-9;]+;48;2;[0-9;]+m" +
                         r"  번호 +\| 분류 +\| 상태 +\| 제목 +".encode() + rb"\x1b\[0m")
        os.write(fd, b"\x1b[<0;8;2M\x1b[<0;8;2mj")
        self.screen(fd, "▶ #92")
        self.assert_quiet()
        for key, number in (("ㅓ",4), ("ㅏ",92), ("j",4), ("k",92)):
            os.write(fd, key.encode())
            self.screen(fd, f"▶ #{number}")
        os.write(fd, b"\r")
        client, params = self.request("pane.get")
        self.assertEqual(params, {"pane_id":"hud"})
        self.respond(client, {"pane":{"pane_id":"hud","focused":True,"tab_id":"tab","workspace_id":"ws"}})
        client, params = self.request("plugin.pane.open")
        self.assertEqual(params["placement"], "popup")
        self.assertEqual(params["entrypoint"], "tui")
        self.assertEqual(set(params["env"]), {"VIBE_HERDR_WORK_LIST_SOCKET"})
        popup, detail = self.start(**params["env"])
        self.respond(client, {})
        data = SGR.sub(b"", self.screen(detail, "결과확인")).decode()
        for marker in ("✓ 초안", "▶ 검토", "업무 상태 진행 중", "☐ 할일항목 — 메모본문", "o 펼치기"):
            self.assertIn(marker, data)
        self.assertNotIn("실행 상태 대기", data)
        # The auxiliary block sits at the bottom of the detail column: expand, then scroll to it.
        os.write(detail, b"o" + b"\x1b[C" * 20)
        data = SGR.sub(b"", self.screen(detail, "local v8")).decode()
        self.assertIn("실행 상태 대기", data)
        os.write(detail, b"\x1b[B")
        self.screen(detail, "▶ #4")
        self.finish(popup, detail)
        self.screen(fd, "▶ #4")
        self.finish(proc, fd)
        self.assertEqual(self.calls(), ["queue-list --all --json","results by-task 92 4 6","todo list 92 4 6"])
        self.assert_quiet()

    def test_IND_03_refresh_reexecutes_in_place_without_scope(self):
        self.env["NO_COLOR"] = "1"
        proc, fd = self.start()
        data = self.screen(fd, "개인항목")
        self.assertIn(b"\x1b[1;4m", data)
        self.assertNotRegex(data, rb"\x1b\[[0-9;]*(?:38|48);")
        self.install("second")
        self.work["title"] = "두번째판"
        self.populate()
        os.write(fd, b"\x12")
        data = self.screen(fd, "두번째판")
        self.assertIn(b"\x1b[?1049l", data)
        self.assertIn(b"\x1b[?1049h", data)
        self.assertIsNone(proc.poll())
        if sys.platform == "darwin":
            mapped = subprocess.check_output(["lsof","-a","-p",str(proc.pid),"-d","txt","-Fn"])
            self.assertIn(os.fsencode(self.link.resolve()), mapped)
        self.finish(proc, fd)
        self.assertEqual(self.calls(), ["queue-list --all --json"]*2)
        self.assertFalse(self.saved.exists())
        self.assert_quiet()

    def test_SIX_03_nine_lines_reserve_header_summary_and_shortcuts(self):
        payload = json.loads(self.fixture.read_text())
        original = payload["items"]
        more = [dict(id=key, title=f"작업{key}", classification="work") for key in (71, 23, 58, 17, 36)]
        for count, expected in [(5, [92, 4, 71, 23, 58]), (7, [92, 4, 71, 23, 58, 17])]:
            with self.subTest(roots=count):
                payload["items"] = original + more[:count - 2]
                self.fixture.write_text(json.dumps(payload))
                proc, fd = self.start(height=9)
                data = SGR.sub(b"", self.screen(fd, f"작업{expected[-1]}"))
                self.assertIn("번호".encode(), data)
                self.assertIn(b"\x1b[8;1H", data)
                self.assertIn(b"\x1b[9;1H", data)
                self.assertIn("Enter 상세".encode(), data)
                self.assertEqual([int(key) for key in re.findall(rb"#(\d+)", data)], expected)
                self.finish(proc, fd)
                self.assert_quiet()
        self.assertEqual(self.calls(), ["queue-list --all --json"] * 2)

    def detail_bar(self, items):
        payload = json.loads(self.fixture.read_text())
        payload["items"] = items
        self.fixture.write_text(json.dumps(payload))
        proc, fd = self.start(height=9)
        bar = PaintedRows(fd)
        bar.until(items[0]["title"])
        return proc, bar

    def open_detail(self, bar, selected):
        os.write(bar.fd, b"\r")
        client, params = self.request("pane.get")
        self.assertEqual(params, {"pane_id": "hud"})
        self.respond(client, {"pane": {"pane_id": "hud", "focused": True,
                                       "tab_id": "tab", "workspace_id": "ws"}})
        client, params = self.request("plugin.pane.open")
        self.assertEqual(params["placement"], "popup")
        self.assertEqual(set(params["env"]), {"VIBE_HERDR_WORK_LIST_SOCKET"})
        proc, fd = self.start(height=28, **params["env"])
        self.respond(client, {})
        detail = PaintedRows(fd)
        detail.until(f"▶ #{selected} ")
        return proc, detail

    def assert_six(self, bar, expected, selected):
        self.assertEqual(sorted(bar.rows), list(range(1, 10)))
        self.assertIn("번호", bar.rows[1])
        tasks = [bar.rows[i] for i in range(2, 8)]
        self.assertEqual([re.findall(r"#(\d+)\s+\|", line) for line in tasks],
                         [[str(key)] for key in expected])
        self.assertEqual([key for key, line in zip(expected, tasks) if "▶" in line],
                         [] if selected is None else [selected])
        self.assertNotRegex(bar.rows[8], r"#\d+\s+\|")
        self.assertIn("Enter 상세", bar.rows[9])

    def test_DETAIL_03_seventh_root_cache_and_six_row_return(self):
        work = self.home / "Project/para/01.Projects"
        personal = self.home / "Project/personal/PARA/01.Projects"
        for folder in (work, personal):
            folder.mkdir(parents=True)
        linked, other, child = work / "W.md", personal / "P.md", work / "child.md"
        linked.write_text("## 개요\nWORK_A")
        other.write_text("## 개요\nPERS_A")
        (work / "Root8.md").write_text("## 개요\nDECOY")
        items = [dict(id=i, title=f"Root{i}", classification="work")
                 for i in (1, 2, 4, 5, 6, 7, 8)]
        items[-1]["request_data"] = {"note_path": str(linked)}
        items.extend([
            dict(id=3, title="Child", classification="work", parent_queue_id=8,
                 parent_title="Root8", request_data={"note_path": str(child)}),
            dict(id=9, title="Root9", classification="personal", request_data={"note_path": str(other)}),
            dict(id=10, title="Root10", classification="personal"),
        ])
        proc, bar = self.detail_bar(items)
        self.assert_six(bar, [1, 2, 4, 5, 6, 7], None)
        for key in (1, 2, 4, 5, 6, 7, 8):
            bar.move("j", key)
        self.assert_six(bar, [2, 4, 5, 6, 7, 8], 8)
        self.assertEqual(self.calls(), ["queue-list --all --json"])
        popup, detail = self.open_detail(bar, 8)
        self.assertIn("WORK_A", detail.detail())
        self.assertIn("Child", detail.detail())
        self.assertNotRegex(detail.detail(), "DECOY|PERS_A")
        detail.move("j", 9)
        self.assertIn("PERS_A", detail.detail())
        self.assertNotIn("WORK_A", detail.detail())
        stamp = linked.stat().st_mtime_ns
        linked.write_text("## 개요\nWORK_B")
        os.utime(linked, ns=(stamp, stamp))
        self.assertEqual(linked.stat().st_mtime_ns, stamp)
        detail.move("k", 8)
        self.assertIn("WORK_A", detail.detail())
        self.assertNotIn("WORK_B", detail.detail())
        detail.move("j", 9)
        os.utime(linked, ns=(stamp, stamp + 10_000_000_000))
        detail.move("k", 8)
        self.assertIn("WORK_B", detail.detail())
        self.assertNotIn("WORK_A", detail.detail())
        detail.move("j", 9)
        linked.chmod(0)
        try:
            detail.move("k", 8)
            self.assertIn("노트 접근 제한", detail.detail())
            self.assertNotRegex(detail.detail(), "WORK_A|WORK_B|PERS_A")
        finally:
            linked.chmod(0o600)
        # Move back inside the scrolled page. Resetting the offset to zero
        # would still show the selection but would bring Root1 back.
        detail.move("k", 7)
        self.finish(popup, detail.fd)
        bar.until("▶ #7 ")
        self.assert_six(bar, [2, 4, 5, 6, 7, 8], 7)
        bar.move("j", 8)
        bar.move("j", 9)
        self.assert_six(bar, [4, 5, 6, 7, 8, 9], 9)
        bar.move("j", 10)
        self.assert_six(bar, [5, 6, 7, 8, 9, 10], 10)
        bar.move("k", 9)
        self.assert_six(bar, [5, 6, 7, 8, 9, 10], 9)
        self.finish(proc, bar.fd)
        self.assertFalse(child.exists())
        # One read each per popup; the checklist read may still be in flight when the popup closes.
        calls = self.calls()
        self.assertEqual(calls[:2], ["queue-list --all --json", "results by-task 1 2 4 5 6 7 8 9 10 3"])
        self.assertIn(calls[2:], ([], ["todo list 1 2 4 5 6 7 8 9 10 3"]))
        self.assert_quiet()

    def test_DETAIL_04_note_notices_keep_queue_and_hide_denied_text(self):
        work = self.home / "Project/para/01.Projects"
        personal = self.home / "Project/personal/PARA/01.Projects"
        for folder in (work, personal):
            folder.mkdir(parents=True)
        dup, denied, private = work / "dup.md", work / "denied.md", personal / "private.md"
        for path in (dup, denied, private):
            path.write_text("## 개요\nFORBIDDEN")
        denied.chmod(0)
        escape, invalid, blank = work / "link.md", work / "bad.md", work / "empty.md"
        escape.symlink_to(private)
        invalid.write_bytes(b"\xff")
        blank.write_text(" \n\t")
        cases = [
            (None, "노트 미연결"), (" ", "연결 경로 공란"),
            (work / "absent.md", "연결 파일 없음"), (blank, "노트 내용 없음"),
            (denied, "노트 접근 제한"), (private, "경로 범위 불일치"),
            (dup, "노트 중복 연결"), (dup, "노트 중복 연결"),
            (escape, "경로 범위 불일치"), (work / "../x.md", "경로 범위 불일치"),
            (invalid, "노트 읽기 미확인"), (work / "a.txt", "경로 범위 불일치"),
            (dup, "경로 범위 불일치"), (None, "노트 미연결"),
        ]
        items = [dict(id=100+i, title=f"Root{100+i}", classification="personal" if i == 12 else "work",
                      request_data={} if path is None else {"note_path": str(path)})
                 for i, (path, _) in enumerate(cases)]
        items[-1]["request_data"]["note_path"] = None
        proc, bar = self.detail_bar(items)
        bar.move("j", 100)
        popup, detail = self.open_detail(bar, 100)
        for i, (_, expected) in enumerate(cases):
            if i:
                detail.move("j", 100+i)
            with self.subTest(queue=100+i):
                text = detail.detail()
                self.assertIn(f"Root{100+i}", text)
                self.assertNotIn("FORBIDDEN", text)
                self.assertIn(expected, text.splitlines())
        self.finish(popup, detail.fd)
        bar.until("▶ #113 ")
        self.finish(proc, bar.fd)
        self.assert_quiet()

    def test_DETAIL_05_cleanup_reaps_popup_before_hud_on_failure(self):
        proc, bar = self.detail_bar([self.work])
        bar.move("j", 92)
        popup, detail = self.open_detail(bar, 92)
        detail.until("결과확인")
        # Simulate unwinding an assertion before the selection changes. The
        # bar may not repaint on return, so teardown must not await a marker.
        with self.assertRaisesRegex(AssertionError, "fixture abort"):
            try:
                self.fail("fixture abort")
            finally:
                self.cleanup_pty(popup, detail.fd)
                self.cleanup_pty(proc, bar.fd)
        self.assertEqual((popup.returncode, proc.returncode), (0, 0))

    def test_DETAIL_06_timeout_is_reported_and_child_reaped(self):
        proc, bar = self.detail_bar([self.work])
        # Drop only this test's quit bytes to exercise the bounded failure path.
        write = os.write

        def drop_quit(fd, data):
            if fd == bar.fd and data == b"q":
                return 1
            return write(fd, data)

        with patch.object(os, "write", side_effect=drop_quit):
            with self.assertRaisesRegex(AssertionError, "did not exit before deadline"):
                self.finish(proc, bar.fd, timeout=0.3)
        self.assertIsNotNone(proc.returncode)
        self.assertNotEqual(proc.returncode, 0)
        with self.assertRaises(ChildProcessError):
            os.waitpid(proc.pid, os.WNOHANG)

    def test_IND_04_tab_layout_does_not_probe_work_process(self):
        work = {"pane_id":"work","workspace_id":"ws","tab_id":"tab","terminal_id":"a"}
        hud = {**work,"pane_id":"hud","label":"현재 상태 · TUI","terminal_id":"b"}
        layout = {"workspace_id":"ws","tab_id":"tab","focused_pane_id":"work","zoomed":False,
                  "root":{"type":"split","direction":"down","ratio":0.8,
                          "first":{"type":"pane","pane_id":"work"},"second":{"type":"pane","pane_id":"hud"}}}
        panes = {"panes":[work,hud]}
        sizes = {"layout":{"area":{"height":40,"width":90},
                           "panes":[{"pane_id":"hud","rect":{"width":90,"height":11}}]}}
        with subprocess.Popen([self.link,"bar","ensure","--current"], env=self.env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            for method, result in [
                ("layout.export", {"layout":layout}), ("pane.list", panes),
                ("pane.process_info", {"process_info":{"foreground_processes":[
                    {"name":"vibe-herdr","argv":[str(self.link),"view"],"pid":42}]}}),
                ("pane.layout",sizes), ("layout.set_split_ratio",{}),
                ("layout.export",{"layout":layout}), ("pane.list",panes), ("pane.layout",sizes)]:
                client, params = self.request(method)
                if method == "pane.process_info":
                    self.assertEqual(params, {"pane_id":"hud"})
                if method == "layout.set_split_ratio":
                    self.assertAlmostEqual(params["ratio"], 29 / 40)
                    layout["root"]["ratio"] = params["ratio"]
                self.respond(client, result)
            output, _ = proc.communicate(timeout=3)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(json.loads(output)["status"], "reused")
        self.assertEqual(json.loads(output)["height_rows"], 11)
        self.assert_quiet()


if __name__ == "__main__":
    unittest.main()
