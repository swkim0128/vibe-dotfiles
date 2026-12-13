"""Isolated PTY contract for the installed-style bar, with no live Herdr or queue."""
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

ROOT = Path(__file__).resolve().parents[1]
BINARY = os.environ.get("HERDR_TEST_BINARY")
SGR = re.compile(rb"\x1b\[[0-9;]*m")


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

    def start(self, **extra):
        master, slave = pty.openpty()
        self.addCleanup(os.close, master)
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 16 if extra else 6, 120, 0, 0))
            proc = subprocess.Popen([self.link, "view"], cwd=self.home, env={**self.env, **extra},
                                    stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        finally:
            os.close(slave)
        self.addCleanup(self.finish, proc, master)
        return proc, master

    def finish(self, proc, master):
        if proc.poll() is None:
            os.write(master, b"q")
            proc.wait(timeout=4)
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
        for marker in ("✓ 초안", "▶ 검토", "업무 상태 진행 중", "실행 상태 대기", "local v8"):
            self.assertIn(marker, data)
        os.write(detail, b"\x1b[B")
        self.screen(detail, "▶ #4")
        self.finish(popup, detail)
        self.screen(fd, "▶ #4")
        self.finish(proc, fd)
        self.assertEqual(self.calls(), ["queue-list --all --json","results by-task 92 4"])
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

    def test_IND_04_tab_layout_does_not_probe_work_process(self):
        work = {"pane_id":"work","workspace_id":"ws","tab_id":"tab","terminal_id":"a"}
        hud = {**work,"pane_id":"hud","label":"현재 상태 · TUI","terminal_id":"b"}
        layout = {"workspace_id":"ws","tab_id":"tab","focused_pane_id":"work","zoomed":False,
                  "root":{"type":"split","direction":"down","ratio":0.8,
                          "first":{"type":"pane","pane_id":"work"},"second":{"type":"pane","pane_id":"hud"}}}
        panes = {"panes":[work,hud]}
        sizes = {"layout":{"area":{"height":40,"width":90},
                           "panes":[{"pane_id":"hud","rect":{"width":90,"height":8}}]}}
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
                self.respond(client, result)
            output, _ = proc.communicate(timeout=3)
        self.assertEqual(proc.returncode, 0)
        self.assertEqual(json.loads(output)["status"], "reused")
        self.assert_quiet()


if __name__ == "__main__":
    unittest.main()
