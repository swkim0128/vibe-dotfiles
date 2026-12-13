"""Herdr status failures must stay unknown and native HUD must fail closed."""

import json
import hashlib
import os
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from datetime import datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

HERDR = Path(__file__).resolve().parents[1] / "herdr"
sys.path.insert(0, str(HERDR))
import hud
import status


class DashboardPortTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.home = Path(directory.name)
        self.hooks = self.home / ".codex/hooks.json"
        self.config = self.home / ".config/vibe-dashboard/config.toml"
        for file in (self.hooks, self.config):
            file.parent.mkdir(parents=True)
        self.hooks.write_text('{"hooks":{}}')
        self.config.write_text("port = 19876")
        self.enterContext(patch.dict(os.environ, {"HOME": str(self.home)}, clear=True))

    def test_no_hook_uses_only_explicit_port_without_importing_producer(self):
        with self.assertRaises(hud.MissingProducer):
            hud.dashboard_script()
        self.assertEqual(hud.dashboard_port(), 19876)
        self.hooks.unlink()
        os.environ["VIBE_DASHBOARD_PORT"] = "19877"
        self.assertEqual(hud.dashboard_port(), 19877)
        del os.environ["VIBE_DASHBOARD_PORT"]
        os.environ["VIBE_DASHBOARD_CONFIG"] = str(self.home / "other.toml")
        (self.home / "other.toml").write_text("port = 19878")
        self.assertEqual(hud.dashboard_port(), 19878)

    def test_ambiguous_hooks_unsafe_file_and_invalid_ports_fail_closed(self):
        hooks = [{"command": f"/{key}/vibe-dashboard-hook.sh"} for key in ("a", "b")]
        self.hooks.write_text(json.dumps({"hooks": {"Stop": [{"hooks": hooks}]}}))
        with self.assertRaisesRegex(ValueError, "not uniquely"):
            hud.dashboard_port()
        self.hooks.write_text("{}")
        for raw in ("port=true", "port=0", "port=65536", "[storage]\nendpoint='http://localhost:19876'"):
            self.config.write_text(raw)
            with self.assertRaises(ValueError):
                hud.dashboard_port()
        self.config.write_text("port=19876")
        self.config.chmod(0o666)
        with self.assertRaisesRegex(ValueError, "unsafe"):
            hud.dashboard_port()


class SidebarTests(unittest.TestCase):
    def test_SCN_01_second_line_only_shows_working_task_without_identity_fallback(self):
        # Given: the same native task title across actual lifecycle states.
        pane = {"agent": "codex", "terminal_title_stripped": "/repo | main | model | 현재 수정 중"}
        for state in ("idle", "done", "blocked", "unknown", "waiting", None):
            with self.subTest(state=state):
                # When / Then: non-working states never publish the ordinary task line.
                self.assertEqual(hud.sidebar_task({**pane, "agent_status": state}, None, {}), "")
        self.assertEqual(hud.sidebar_task({**pane, "agent_status": "working"}, None, {}), "현재 수정 중")
        for task in ("", "작업 미확인", "작업 제목 미확인", "모델 미확인",
                     "00000000-0000-0000-0000-111111111111"):
            with self.subTest(task=task):
                # When / Then: absent content never becomes a placeholder or session ID.
                missing = {**pane, "agent_status": "working",
                           "terminal_title_stripped": f"/repo | main | model | {task}"}
                self.assertEqual(hud.sidebar_task(missing, None, {}), "")

    def test_project_mapping_does_not_use_issue_alias_as_project_name(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "terminal-backends.json").write_text(json.dumps({"project_mappings": ["projects.txt"]}))
            (root / "projects.txt").write_text("DWDEV-2959|/repo/BillingMPAdmin|issue\nBillingMPAdmin|/repo/BillingMPAdmin|repo\n")
            with patch.dict(os.environ, {"VIBE_TOOLS_DIR": directory,
                                         "VIBE_TERMINAL_BACKENDS": str(root / "terminal-backends.json")}):
                self.assertEqual(hud.project_names(), [(Path("/repo/BillingMPAdmin"), "BillingMPAdmin")])

    def test_project_alias_prefers_longest_match_and_accepts_linked_worktree(self):
        mappings = [(Path("/repo/shop/ashop"), "ashop"), (Path("/repo/shop"), "shop")]
        self.assertEqual(hud.sidebar_project({"cwd": "/repo/shop/ashop/src"}, mappings), mappings[0])
        self.assertEqual(hud.sidebar_project({"cwd": "/worktree/feature", "project_root": "/repo/shop/ashop"}, mappings), mappings[0])
        self.assertEqual(hud.sidebar_project({"cwd": "/repo/shop/ashop-extra"}, mappings), mappings[1])

    def test_sidebar_titles_follow_project_membership_at_each_refresh(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            project = root / "repo"
            project.mkdir()
            alias = root / "alias"
            alias.symlink_to(project, target_is_directory=True)
            socket_path = root / "socket"
            socket_path.touch()
            first = {"agent": "codex", "pane_id": "w1:p1", "terminal_id": "term_1",
                     "workspace_id": "w1", "tab_id": "w1:t1", "cwd": str(project),
                     "agent_status": "working", "sidebar_role": "검토", "terminal_title_stripped": "기존 첫 제목",
                     "agent_session": {"agent": "codex", "kind": "id", "source": "herdr:codex",
                                       "value": "00000000-0000-0000-0000-111111111111"}}
            second = {**first, "pane_id": "w2:p1", "terminal_id": "term_2", "workspace_id": "w2",
                      "tab_id": "w2:t1", "cwd": str(alias), "sidebar_role": None, "agent_status": "idle",
                      "terminal_title_stripped": "기존 둘째 제목",
                      "agent_session": {**first["agent_session"], "value": "00000000-0000-0000-0000-222222222222"}}
            other = {**second, "pane_id": "w3:p1", "cwd": str(root / "other" / "repo"),
                     "agent_session": None}
            generation = socket_path.stat().st_ino
            with patch.dict(os.environ, {"HERDR_SOCKET_PATH": str(socket_path),
                                         "HERDR_ACTIVE_WORKSPACE_ID": ""}), patch.object(
                    hud, "project_names", return_value=[]), patch.object(
                    hud, "dashboard", side_effect=ImportError), patch.object(hud, "rpc") as call:
                def refresh(*panes):
                    call.reset_mock()
                    before = json.dumps(panes)
                    hud.refresh_sidebar({"generation": generation, "panes": panes})
                    self.assertEqual(json.dumps(panes), before)
                    self.assertEqual(len(call.mock_calls), len(panes))
                    tokens_by_pane = {}
                    for report in call.mock_calls:
                        self.assertEqual(report.args, ("pane.report_metadata",))
                        self.assertEqual(set(report.kwargs),
                                         {"pane_id", "source", "agent", "tokens", "seq", "ttl_ms"})
                        self.assertEqual(report.kwargs["ttl_ms"], 15000)
                        tokens_by_pane[report.kwargs["pane_id"]] = report.kwargs["tokens"]
                    return tokens_by_pane

                single = {"project_name": "repo", "sidebar_task": "",
                          "sidebar_title": "repo", "sidebar_context": ""}
                self.assertEqual(refresh(first)[first["pane_id"]], single)
                multiple = refresh(first, second, other)
                self.assertEqual(multiple[first["pane_id"]],
                                 {**single, "sidebar_title": "검토", "sidebar_context": "111111111111 · repo"})
                self.assertEqual(multiple[second["pane_id"]],
                                 {**single, "sidebar_title": "기존 둘째 제목", "sidebar_context": "222222222222 · repo"})
                self.assertEqual(multiple[other["pane_id"]], single)
                moved = {**second, "tab_id": "w2:t2", "agent_status": "done", "agent_session": None}
                self.assertEqual(refresh(first, moved)[second["pane_id"]],
                                 {**single, "sidebar_title": "기존 둘째 제목", "sidebar_context": "w2:p1 · repo"})
                self.assertEqual(refresh(moved)[second["pane_id"]], single)

    def test_current_task_matches_official_session_and_rejects_stale_or_ambiguous_state(self):
        for age, watching, count, expected in ((0, True, 1, "T-A · 첫째 작업"),
                                               (45, True, 1, ""),
                                               (0, False, 1, ""),
                                               (0, True, 2, "")):
            with self.subTest(age=age, watching=watching, count=count):
                native = "11000000-0000-0000-0000-000000000000"
                pane = {"agent": "codex", "agent_status": "working", "cwd": "/repo",
                        "foreground_cwd": "/repo", "agent_session":
                        {"agent": "codex", "kind": "id", "source": "herdr:codex", "value": native}}
                digest = hashlib.sha256(native.encode()).hexdigest()
                relay = {"schema": 1, "scope": "work", "harness": "codex", "session_id": native,
                         "observation_status": "watching" if watching else "unknown", "revision": 7,
                         "updated_at": (datetime.now().astimezone() - timedelta(seconds=age)).isoformat(),
                         "current": ["r1", "r2"][:count]}
                tasks = [{"task_id": f"T-{letter}", "title": title,
                          "assignments": [{"session_id": native, "harness": "codex", "current_request_id": rid}],
                          "requests": {rid: {"status": "in-progress"}}}
                         for letter, rid, title in (("A", "r1", "첫째 작업"), ("B", "r2", "둘째 작업"))]
                monitor = {"scope": "work", "revision": 7, "tasks": tasks}
                paths = {f"/state/hud/requests/codex-{digest}-work.json": relay,
                         "/state/tracking/work/monitor.json": monitor}
                def read(path):
                    if str(path) not in paths:
                        raise FileNotFoundError(path)
                    return paths[str(path)]
                module = SimpleNamespace(read_json=read, state_directory=lambda _: Path("/state/hud"))
                self.assertEqual(hud.sidebar_task(pane, module, {}), expected)

    def test_queue_relay_uses_exact_owner_wait_and_terminal_generation(self):
        native = "22000000-0000-0000-0000-000000000000"
        pane = {"pane_id": "w1:p2", "agent": "codex", "agent_status": "working", "cwd": "/repo",
                "foreground_cwd": "/repo", "terminal_id": "term_1", "agent_session":
                {"agent": "codex", "kind": "id", "source": "herdr:codex", "value": native}}
        records = [{"id": 83, "owner_tool": "codex", "owner_conversation_id": native,
                    "status": "running", "request_data":
                    {"goal": "EP URL", "control": {"wait": {"kind": "external"}}}}]
        with tempfile.TemporaryDirectory() as directory:
            socket_path = Path(directory) / "herdr.sock"
            hud.publish_sidebar_queue(socket_path, 1, pane, "codex", native, records)
            self.assertEqual(hud.sidebar_task(pane, None, {}, socket_path, 1), "#83 · EP URL · 외부 대기")
            self.assertEqual(hud.sidebar_task({**pane, "terminal_id": "term_2"}, None, {}, socket_path, 1), "")
            self.assertEqual(hud.sidebar_task(pane, None, {}, socket_path, 2), "")
            hud.publish_sidebar_queue(socket_path, 1, pane, "codex", native, records + [{**records[0], "id": 84}])
            self.assertEqual(hud.sidebar_task(pane, None, {}, socket_path, 1), "")
            hud.publish_sidebar_queue(socket_path, 1, pane, "codex", native, [])
            self.assertEqual(hud.sidebar_task(pane, None, {}, socket_path, 1), "")


class DisplayTests(unittest.TestCase):
    def test_dock_missing_empty_stale_and_plain(self):
        with tempfile.TemporaryDirectory() as directory:
            cache = Path(directory)
            self.assertEqual(status.dock(cache, time.time()), "알림?")
            raw = cache / "dock-badges.raw"
            raw.write_text("")
            self.assertEqual(status.dock(cache, time.time()), "알림?")
            raw.write_text("Slack=3\nMail=2")
            self.assertEqual(status.dock(cache, time.time()), "Slack:3 Mail:2")
            os.utime(raw, (1, 1))
            self.assertEqual(status.dock(cache, time.time()), "알림?오래됨")
            raw.unlink()
            raw.mkdir()
            self.assertEqual(status.dock(cache, time.time()), "알림?")

    def test_usage_redacts_provider_data_and_unknown_windows(self):
        payload = [{"provider": "codex", "usage": {"accountEmail": "private",
                    "secondary": {"usedPercent": 81}, "primary": None}}]
        self.assertEqual(status.usage_value(payload), "Codex 주19%")
        self.assertEqual(status.usage_value([]), "CB?데이터없음")
        with tempfile.TemporaryDirectory() as directory:
            with patch.object(status.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps(payload))):
                self.assertEqual(status.usage(Path(directory), 100), "Codex 주19%")
            saved = (Path(directory) / "herdr-codexbar.json").read_text()
            self.assertNotIn("private", saved)
            self.assertNotIn("accountEmail", saved)

    def test_usage_timeout_missing_binary_and_bad_response(self):
        failures = [(subprocess.TimeoutExpired("codexbar", 8), "CB?시간초과"),
                    (FileNotFoundError(), "CB?미설치"), (ValueError(), "CB?조회실패")]
        for error, expected in failures:
            with self.subTest(expected=expected), tempfile.TemporaryDirectory() as directory:
                with patch.object(status.subprocess, "run", side_effect=error):
                    self.assertEqual(status.usage(Path(directory), 100), expected)

    def test_terminal_formats_and_cell_width(self):
        self.assertEqual(status.plain("#[fg=red]\x1b[31mSlack\n:3"), "Slack:3")
        self.assertEqual(status.plain("한글abc", 5), "한글a…")
        with patch.object(status, "run", return_value="## main...origin/main\n M file"):
            value = status.context({"HERDR_ACTIVE_PANE_ID": "w2:p7", "HERDR_ACTIVE_PANE_CWD": "/tmp/proj"})
            self.assertEqual(value, "w2:p7 proj main*")

    def test_usage_failure_keeps_bounded_last_success_and_marks_stale(self):
        for now, expected in ((200, "Codex 주19%~100s"), (500, "CB 오래됨(400s)")):
            with self.subTest(now=now), tempfile.TemporaryDirectory() as directory:
                cache = Path(directory)
                (cache / "herdr-codexbar.json").write_text(json.dumps(
                    {"at": 100, "label": "Codex 주19%", "good_at": 100, "good_label": "Codex 주19%"}))
                with patch.object(status.subprocess, "run", side_effect=subprocess.TimeoutExpired("cb", 8)):
                    self.assertEqual(status.usage(cache, now), expected)


class QueueDisplayTests(unittest.TestCase):
    def setUp(self):
        self.definition = {"definition_id": "common-workflow", "version": 1,
                           "stages": [{"id": "plan"}, {"id": "verify"}]}
        self.execution = {"definition_id": "common-workflow", "definition_version": 1,
                          "current_stage": "verify", "completed_stages": ["plan"]}
        self.item = {"id": 84, "kind": "request", "key": "personal-test", "status": "running",
                     "owner_tool": "codex", "owner_conversation_id": "recorded-owner",
                     "request_data": {"definition": self.definition}}

    def test_deployment_wait_is_distinct_from_execution_and_final_review(self):
        steps = ["local_verify", "deploy_prepare", "deploy", "request_review", "requester_confirm"]
        self.definition.update(definition_id="deployment-workflow", stages=[{"id": step} for step in steps])
        self.execution.update(definition_id="deployment-workflow", current_stage=steps[-1], completed_stages=steps[:-1])
        record = hud.task_record(self.item, self.execution)
        self.assertEqual((record["state"], record["priority"], record["waiting"]), ("요청자 확인 대기", 1, True))
        self.assertEqual(record["stages"][-1], {"id": "requester_confirm", "state": "blocked"})
        self.item.update(status="done", completion_confirmed=True, completion_token="final-token")
        self.execution["completed_stages"] = steps
        record = hud.task_record(self.item, self.execution)
        self.assertTrue(record["completion_confirmed"])
        self.assertFalse(record["needs_review"])

    def test_scn_84_01_assignment_and_verify_follow_queue_record(self):
        record = hud.task_record(self.item, self.execution)
        self.assertEqual((record["owner_tool"], record["owner_thread"]), ("codex", "recorded-owner"))
        self.assertEqual((record["stage"], record["state"]), ("verify", "검증 중"))
        self.assertEqual((record["needs_review"], record["priority"]), (False, 3))
        self.assertEqual(record["stages"][1], {"id": "verify", "state": "current"})
        self.item["status"] = "queued"
        record = hud.task_record(self.item, self.execution)
        self.assertEqual((record["queue_status"], record["state"]), ("queued", "단계 기록"))
        self.assertEqual(record["stages"][1], {"id": "verify", "state": "recorded"})
        self.assertEqual(record["priority"], 2)

    def test_scn_84_02_wait_preserves_entire_reason(self):
        reason = "긴 의존 사유 " * 80 + "\n마지막 조건"
        self.item["request_data"]["control"] = {"wait": {"kind": "external", "reason": reason}}
        record = hud.task_record(self.item, self.execution)
        self.assertEqual((record["state"], record["waiting"], record["wait"]), ("외부 대기", True, reason))
        self.assertEqual(record["stages"][1], {"id": "verify", "state": "blocked"})
        self.assertEqual(record["priority"], 1)
        self.item["control_scope"] = {"paused": 1, "evidence": "사용자 선택 대기"}
        record = hud.task_record(self.item, self.execution)
        self.assertEqual((record["state"], record["wait"]), ("Question 대기", "사용자 선택 대기"))

    def test_verification_dependency_wait_keeps_its_label(self):
        self.item["request_data"]["control"] = {"wait": {"kind": "verification", "reason": "검증 자료 대기"}}
        record = hud.task_record(self.item, self.execution)
        self.assertEqual((record["state"], record["priority"]), ("의존 대기", 1))

    def test_scn_84_03_legacy_row_retains_unknown_stage_flow(self):
        self.item["request_data"] = {}
        self.item["status"] = "queued"
        record = hud.task_record(self.item, None, self.definition)
        self.assertIsNone(record["classification"])
        self.assertEqual(record["goal"], "")
        self.assertEqual([stage["state"] for stage in record["stages"]], ["unknown", "unknown"])

    def test_scn_32_01_classification_is_independent_of_request_and_goal(self):
        # Given: three explicit API values, independent text and a long goal.
        goal = "개인이라는 단어가 있는 업무 목표 " * 100
        self.item.update(text="요청 원문", request_data={"goal": goal})
        for value in ("personal", "work", None):
            with self.subTest(classification=value):
                self.item["classification"] = value
                # When: the public queue row becomes a TUI record.
                record = hud.task_record(self.item, None)
                # Then: no inferred prefix, text fallback or pre-display truncation.
                self.assertEqual((record["text"], record["classification"], record["goal"]),
                                 ("요청 원문", value, goal))

    def test_scn_32_02_missing_classification_never_uses_key_note_or_title(self):
        for key in ("personal-example", "DWDEV-1000", "slack-C123ABC-1794460950000000"):
            with self.subTest(key=key):
                # Given: old API data with several formerly inferred signals.
                self.item.update(key=key, text="업무·개인 요청", request_data={
                    "note_path": str(Path.home() / "Project" / "para" / "note.md")})
                # When / Then: missing fields stay unset and goals stay separate.
                record = hud.task_record(self.item, None)
                self.assertEqual((record["classification"], record["text"], record["goal"]),
                                 (None, "업무·개인 요청", ""))

    def test_verify_requires_current_completion_evidence_before_review_priority(self):
        self.item.update(status="done", completion_token="v1", completion_confirmed=False)
        self.assertFalse(hud.task_record(self.item, self.execution)["needs_review"])
        self.execution["completed_stages"].append("verify")
        record = hud.task_record(self.item, self.execution)
        self.assertEqual((record["priority"], record["state"]), (4, "검증완료·확인대기"))
        self.item["completion_review"] = "deferred"
        self.assertEqual(hud.task_record(self.item, self.execution)["priority"], 1)
        self.item["completion_review"] = None
        self.execution["definition_version"] = 2
        self.assertFalse(hud.task_record(self.item, self.execution)["needs_review"])

    def test_company_bridge_rejects_legacy_rows_without_mapping_them(self):
        context = (None, None, None, {"cwd": str(HERDR)}, None, "thread", 1, None, ["thread"])
        completed = {**self.execution, "completed_stages": ["plan", "verify"]}
        waiting = {"definition": self.definition, "execution": self.execution,
                   "control": {"wait": {"kind": "external", "reason": "waiting"}}}
        rows = [
            {**self.item, "id": 6, "status": "queued", "request_data": {}},
            {**self.item, "id": 83, "request_data": waiting},
            {**self.item, "id": 8, "request_data": {"definition": self.definition, "execution": self.execution}},
            {**self.item, "id": 4, "status": "done", "completion_token": "v1",
             "request_data": {"definition": self.definition, "execution": completed}},
            {**self.item, "id": 9, "status": "done", "completion_confirmed": True},
        ]
        def read(args, **kwargs):
            return SimpleNamespace(stdout=json.dumps(rows))
        with patch.object(hud, "bound_parent", return_value=context), patch.object(hud, "recheck_parent"), \
                patch.object(hud, "rpc", return_value={"process_info": {"foreground_processes": [
                    {"pid": 1, "cwd": str(HERDR)}]}}), patch.object(hud.shutil, "which", return_value="vibe-agent-workspace"), \
                patch.object(hud.subprocess, "run", side_effect=read) as read_cli:
            with self.assertRaisesRegex(ValueError, "legacy fallback disabled"):
                hud.current_task({"parent_pane": "fixture"})
        self.assertEqual(read_cli.call_count, 1)
        self.assertEqual(read_cli.call_args.args[0][1:3], ["queue-list", "--all"])

    def test_transient_queue_errors_recheck_parent_before_returning_binding(self):
        binding = ["thread", 1, "stamp"]
        context = (None, None, None, {"cwd": str(HERDR)}, None, "thread", 1, "stamp", binding)
        rpc = {"process_info": {"foreground_processes": [{"pid": 1, "cwd": str(HERDR)}]}}
        errors = [
            subprocess.TimeoutExpired("vibe", 4),
            subprocess.CalledProcessError(2, "vibe", stderr='{"error":"database is locked"}'),
        ]
        with patch.object(hud, "bound_parent", return_value=context), patch.object(hud, "rpc", return_value=rpc), \
                patch.object(hud.shutil, "which", return_value="vibe-agent-workspace"), patch.object(hud, "recheck_parent") as recheck, \
                patch.object(hud.subprocess, "run") as read:
            for error in errors:
                with self.subTest(error=type(error).__name__):
                    recheck.reset_mock()
                    read.side_effect = error
                    outcome = hud.current_task({"parent_pane": "fixture"})
                    self.assertEqual((outcome["state"], outcome["view"], outcome["binding"], outcome["read_only"]),
                                     ("transient_failure", "unified", None, True))
                    recheck.assert_called_once()
            read.side_effect = None
            read.return_value = SimpleNamespace(stdout="{")
            self.assertEqual(hud.current_task({"parent_pane": "fixture"})["error_type"], "JSONDecodeError")
            read.side_effect = subprocess.CalledProcessError(2, "vibe", stderr="authorization failed")
            recheck.reset_mock()
            with self.assertRaises(subprocess.CalledProcessError):
                hud.current_task({"parent_pane": "fixture"})
            recheck.assert_not_called()
            read.side_effect = subprocess.TimeoutExpired("vibe", 4)
            recheck.side_effect = hud.ScopeError("parent conversation changed")
            with self.assertRaises(hud.ScopeError):
                hud.current_task({"parent_pane": "fixture"})


class CompanyQueueProjectionTests(unittest.TestCase):
    def setUp(self):
        statuses = [(20, "queued", "대기"), (4, "in_progress", "진행 중"),
                    (88, "condition_wait", "조건 대기"), (3, "confirmation_wait", "확인 대기"),
                    (9, "on_hold", "보류"), (5, "done", "완료"), (6, "cancelled", "취소")]
        items = [{"scope": "company", "id": ident, "title": f"제목 {ident}",
                  "business_status": status, "business_status_label": label,
                  "execution_status": "running", "phase": "plan", "urgent": None, "important": True,
                  "received_at": "2026-11-29T09:00:00+09:00", "updated_at": "2026-11-29T10:00:00+09:00",
                  "parent_queue_id": None, "parent_title": None,
                  "progress": {"numerator": 0, "denominator": 0, "percent": None, "complete": True},
                  "source": None, "version": f"cas-{ident}"} for ident, status, label in statuses]
        items[0]["progress"] = {"numerator": 2, "denominator": 3, "percent": 66.7, "complete": True}
        items[1].update(parent_queue_id=20, parent_title="상위 짧은 제목")
        self.envelope = {"ok": True, "result": {"api_version": "company-queue/v1", "scope": "company",
                                                "contract_ready": True, "api_ready": False,
                                                "items": items, "ordering": "draft-api-order"}}

    def test_api_order_hidden_states_and_raw_progress_are_preserved(self):
        # SCN-COMPANY-01~03: API 순서/업무 상태/부모·진행률을 원본 변경 없이 투영한다.
        before = json.dumps(self.envelope, sort_keys=True)
        result = hud.company_queue_projection(self.envelope)
        self.assertEqual([row["id"] for row in result["records"]], [20, 4, 88, 3, 9])
        self.assertEqual([row["state"] for row in result["records"]],
                         ["대기", "진행 중", "조건 대기", "확인 대기", "보류"])
        self.assertEqual(result["records"][0]["progress"], {"numerator": 2, "denominator": 3, "percent": 66.7, "complete": True})
        child = result["records"][1]
        self.assertEqual((child["parent_queue_id"], child["parent_title"]), (20, "상위 짧은 제목"))
        self.assertEqual(child["progress"], {"numerator": 0, "denominator": 0, "percent": None, "complete": True})
        self.assertIsNone(child["urgent"])
        self.assertEqual((child["queue_status"], child["business_status"]), ("running", "in_progress"))
        self.assertEqual((result["queued_count"], result["review_count"]), (1, 1))
        self.assertEqual(result["ordering"], "draft-api-order")
        self.assertTrue(result["read_only"])
        self.assertFalse(result["company_api"]["api_ready"])
        self.assertEqual(json.dumps(self.envelope, sort_keys=True), before)

    def test_latest_user_report_is_optional_and_does_not_change_business_or_execution(self):
        child = self.envelope["result"]["items"][1]
        child["execution_status"] = "queued"
        child["parent_link"] = {"kind": "user_confirmed_pending", "remote_parent_asserted": False}
        report = {"current_description": "현재 구현 설명", "next_action": "다음 검증",
                  "user_reported_current_progress": {"text": "사용자 제공 진행", "provenance": "user"}}
        child["latest_user_input"] = {"text": json.dumps(report), "approval": {"approved": True}, "actor": "user"}
        before = json.dumps(self.envelope, sort_keys=True)
        record = hud.company_queue_projection(self.envelope)["records"][1]
        self.assertEqual(record["user_report"], {"current_description": "현재 구현 설명", "next_action": "다음 검증",
                                               "user_reported_current_progress": "사용자 제공 진행"})
        self.assertEqual((record["business_status"], record["execution_status"]), ("in_progress", "queued"))
        self.assertEqual((record["parent_queue_id"], record["parent_title"]), (20, "상위 짧은 제목"))
        self.assertNotIn("approval", record)
        self.assertNotIn("remote_parent_asserted", record)
        self.assertEqual(json.dumps(self.envelope, sort_keys=True), before)
        for value in [None, {}, {"text": "invalid JSON"}, {"text": "null"}, {"text": "[]"},
                      {"text": '{"current_description":42,"next_action":null}' }]:
            with self.subTest(value=value):
                child["latest_user_input"] = value
                row = hud.company_queue_projection(self.envelope)["records"][1]
                self.assertEqual(row["user_report"], {})
                self.assertEqual(row["text"], "제목 4")

    def test_list_uses_only_exact_title_and_missing_title_never_uses_description(self):
        titles = [(2, "[온보딩] DB 설계 및 모델링"), (1, "통합몰 업체 이관 · 레거시 동기화"),
                  (3, "통합몰 마이그레이션"), (4, "입점신청 API 개발")]
        items = self.envelope["result"]["items"][:4]
        self.envelope["result"]["items"] = items
        for item, (ident, title) in zip(items, titles):
            item.update(id=ident, title=title, description="목록에 넣지 않는 설명", request_text="요청 원문")
            item["latest_user_input"] = {"text": json.dumps({"current_description": "상세 설명 보존"})}
        before = json.dumps(self.envelope, sort_keys=True)
        rows = hud.company_queue_projection(self.envelope)["records"]
        self.assertEqual([(row["id"], row["text"]) for row in rows], titles)
        self.assertTrue(all(not row["title_missing"] for row in rows))
        self.assertTrue(all(row["user_report"]["current_description"] == "상세 설명 보존" for row in rows))
        self.assertEqual(json.dumps(self.envelope, sort_keys=True), before)
        for title in [None, "", "  \n\t"]:
            items[0]["title"] = title
            row = hud.company_queue_projection(self.envelope)["records"][0]
            self.assertEqual(row["text"], "제목 없음")
            self.assertTrue(row["title_missing"])
            self.assertEqual(row["user_report"]["current_description"], "상세 설명 보존")
        del items[0]["title"]
        self.assertEqual(hud.company_queue_projection(self.envelope)["records"][0]["text"], "제목 없음")

    def test_business_definition_and_current_stage_are_independent_of_execution(self):
        child = self.envelope["result"]["items"][1]
        workflow = {"definition_id": "common-workflow", "version": 3, "execution_binding": False,
                    "stages": [{"id": "request_review", "label": "사용자 검토"}]}
        current = {"id": "request_review", "label": "사용자 검토", "state": "user_review",
                   "completion_claim": False, "reason": "사용자 제공 근거", "evidence": {"passed": 29, "failed": 5, "all_passed": False}}
        child.update(business_workflow=workflow, business_current_stage=current, execution_status="queued", phase=None)
        before = json.dumps(self.envelope, sort_keys=True)
        row = hud.company_queue_projection(self.envelope)["records"][1]
        self.assertEqual(row["business_workflow"], workflow)
        self.assertEqual(row["business_current_stage"], current)
        self.assertEqual(row["workflow_flow"], [{"id": "request_review", "label": "사용자 검토", "state": "current"}])
        self.assertEqual(row["importance_label"], "중요")
        self.assertEqual((row["execution_status"], row["phase"]), ("queued", None))
        self.assertEqual(json.dumps(self.envelope, sort_keys=True), before)
        del child["business_current_stage"]
        row = hud.company_queue_projection(self.envelope)["records"][1]
        self.assertEqual(row["business_workflow"], workflow)
        self.assertIsNone(row["business_current_stage"])
        self.assertEqual(row["workflow_flow"][0]["state"], "neutral")
        child["important"] = None
        self.assertEqual(hud.company_queue_projection(self.envelope)["records"][1]["importance_label"], "")
        del child["business_workflow"]
        self.assertIsNone(hud.company_queue_projection(self.envelope)["records"][1]["business_workflow"])

    def test_explicit_stage_completions_preserve_current_and_unconfirmed_stages(self):
        # SCN-COMPANY-STAGES-01: 완료 시각 대신 API 명시 완료를 표시하고 현재·미확인을 보존한다.
        stages = [("intake", "접수"), ("requirements", "요구 확인"), ("plan", "계획"),
                  ("test_design", "테스트 설계"), ("implement", "구현"), ("local_verify", "검증"),
                  ("report", "보고"), ("deploy", "배포"), ("requester_confirm", "확인")]
        expected = [("intake", "접수"), ("plan", "계획"), ("test_design", "설계"),
                    ("implement", "구현"), ("local_verify", "검증"), ("report", "보고"),
                    ("deploy", "배포"), ("requester_confirm", "확인")]
        items = self.envelope["result"]["items"][:4]
        self.envelope["result"]["items"] = items
        for item, ident in zip(items, [2, 1, 3, 4]):
            current = "implement" if ident in (1, 3) else "local_verify"
            item.update(id=ident, business_status="in_progress", business_status_label="진행 중",
                        execution_status="queued", phase=None, owner={"tool": "codex", "conversation_id": "original-owner"},
                        parent_queue_id={1: 3, 4: 1}.get(ident), parent_title="부모 제목" if ident in (1, 4) else None,
                        business_workflow={"definition_id": "deployment-workflow", "version": 4,
                                           "schema_version": 2, "execution_binding": False,
                                           "stages": [{"id": key, "label": label} for key, label in stages]},
                        business_current_stage={"id": current},
                        business_stage_statuses=[{"id": key, "status": "completed" if index < 4 else None,
                                                  "completion": {"actual_completed_at": None, "mode": "user_confirmed",
                                                                 "provenance": "native_user_statement"} if index < 4 else None}
                                                 for index, (key, _) in enumerate(stages)])
        before = json.dumps(self.envelope, sort_keys=True)
        rows = hud.company_queue_projection(self.envelope)["records"]
        self.assertEqual([row["id"] for row in rows], [2, 1, 3, 4])
        for row, item in zip(rows, items):
            with self.subTest(ident=row["id"]):
                states = (["completed"] * 3 + ["current", "neutral", "neutral", "neutral", "neutral"]
                          if row["id"] in (1, 3) else
                          ["completed"] * 3 + ["neutral", "current", "neutral", "neutral"])
                self.assertEqual(row["workflow_flow"], [{"id": key, "label": label, "state": state}
                                                       for (key, label), state in zip(expected, states)])
                self.assertEqual(row["business_current_stage"]["current_position"], 4 if row["id"] in (1, 3) else 5)
                self.assertEqual(row["business_current_stage"]["total_stages"], 8)
                self.assertEqual(row["business_workflow"], item["business_workflow"])
                self.assertEqual(row["business_stage_statuses"], item["business_stage_statuses"])
                self.assertEqual((row["parent_queue_id"], row["parent_title"]),
                                 (item["parent_queue_id"], item["parent_title"]))
                self.assertEqual((row["execution_status"], row["queue_status"], row["phase"]), ("queued", "queued", None))
        self.assertEqual(json.dumps(self.envelope, sort_keys=True), before)
        items[0]["business_stage_statuses"].append({"id": "local_verify", "status": "completed"})
        self.assertEqual(hud.company_queue_projection(self.envelope)["records"][0]["workflow_flow"][4]["state"], "current")
        del items[1]["business_stage_statuses"][2]
        self.assertEqual(hud.company_queue_projection(self.envelope)["records"][1]["workflow_flow"][1]["state"], "neutral")

        already_current = items[0]
        already_current["business_workflow"].update(
            version=5, stages=[{"id": key, "label": label} for key, label in expected])
        already_current["business_current_stage"].update(label="검증", current_position=5, total_stages=8)
        already_current["business_stage_statuses"] = [
            {"id": "plan", "status": "completed"},
        ]
        result = hud.company_queue_projection(self.envelope)["records"][0]
        self.assertEqual(result["business_current_stage"], already_current["business_current_stage"])
        self.assertEqual(result["workflow_flow"][1], {"id": "plan", "label": "계획", "state": "completed"})

    def test_hierarchy_metadata_preserves_api_order_visible_and_hidden_parent_context(self):
        # SCN-COMPANY-HIERARCHY-01: 정렬·부모 재구성 없이 API 표시 계층을 보존한다.
        items = self.envelope["result"]["items"][:4]
        self.envelope["result"]["items"] = items
        self.envelope["result"]["ordering"] = {"mode": "hierarchy_preorder",
                                                  "applies_to": "roots_and_siblings", "children_contiguous": True}
        for item, ident, depth, parent in zip(items, [2, 3, 1, 4], [0, 0, 1, 2], [None, None, 3, 1]):
            ancestors = [] if parent is None else [{"id": 3, "title": "뿌리", "visible": True}]
            if ident == 4:
                ancestors.append({"id": 1, "title": "직계 부모", "visible": True})
            item.update(id=ident, parent_queue_id=parent, parent_title="부모" if parent else None,
                        display_depth=depth, display_parent_queue_id=parent,
                        display_parent_hidden=False, ancestor_context=ancestors)
        before = json.dumps(self.envelope, sort_keys=True)
        result = hud.company_queue_projection(self.envelope)
        self.assertEqual([row["id"] for row in result["records"]], [2, 3, 1, 4])
        self.assertEqual(result["ordering"], self.envelope["result"]["ordering"])
        for row, item in zip(result["records"], items):
            for field in ["parent_queue_id", "display_depth", "display_parent_queue_id", "display_parent_hidden", "ancestor_context"]:
                self.assertEqual(row[field], item[field])
        self.assertEqual(json.dumps(self.envelope, sort_keys=True), before)
        items[3].update(display_depth=0, display_parent_queue_id=None, display_parent_hidden=True,
                        ancestor_context=[{"id": 3, "title": "뿌리", "visible": True},
                                          {"id": 1, "title": "숨긴 부모", "visible": False}])
        row = hud.company_queue_projection(self.envelope)["records"][3]
        self.assertEqual((row["parent_queue_id"], row["display_depth"], row["display_parent_queue_id"]), (1, 0, None))
        self.assertTrue(row["display_parent_hidden"])
        self.assertEqual(row["ancestor_context"], items[3]["ancestor_context"])

    def test_stage_statuses_are_optional_but_explicit_non_lists_are_rejected(self):
        # SCN-COMPANY-STAGES-02: 잘못된 완료 상태 계약을 완료 없음으로 숨기지 않는다.
        item = self.envelope["result"]["items"][0]
        item["business_workflow"] = {"stages": [{"id": "intake", "label": "접수"}]}
        self.assertEqual(hud.company_queue_projection(self.envelope)["records"][0]["workflow_flow"],
                         [{"id": "intake", "label": "접수", "state": "neutral"}])
        for invalid in [None, {}, "", False, 0, {"id": "intake"}]:
            with self.subTest(invalid=invalid):
                item["business_stage_statuses"] = invalid
                before = json.dumps(self.envelope, sort_keys=True)
                with self.assertRaisesRegex(ValueError, "stage statuses contract unavailable"):
                    hud.company_queue_projection(self.envelope)
                self.assertEqual(json.dumps(self.envelope, sort_keys=True), before)

    def test_unknown_version_and_unmapped_status_are_not_inferred(self):
        cases = [("api_version", "future-version"), ("scope", "personal"), ("ordering", None),
                 ("contract_ready", False), ("api_ready", "true")]
        for key, value in cases:
            with self.subTest(key=key):
                invalid = json.loads(json.dumps(self.envelope))
                if key == "ordering":
                    del invalid["result"][key]
                else:
                    invalid["result"][key] = value
                with self.assertRaises(ValueError):
                    hud.company_queue_projection(invalid)
        invalid = json.loads(json.dumps(self.envelope))
        invalid["result"]["items"][0]["business_status"] = "failed"
        before = json.dumps(invalid, sort_keys=True)
        with self.assertRaises(ValueError):
            hud.company_queue_projection(invalid)
        self.assertEqual(json.dumps(invalid, sort_keys=True), before)

    def test_incomplete_child_progress_remains_unknown_and_readiness_is_preserved(self):
        snapshot = self.envelope["result"]
        snapshot["api_ready"] = True
        snapshot["items"][0]["progress"] = {"numerator": 1, "denominator": 2, "percent": None, "complete": False}
        result = hud.company_queue_projection(self.envelope)
        self.assertIsNone(result["records"][0]["progress"]["percent"])
        self.assertEqual(result["records"][0]["progress"]["denominator"], 2)
        self.assertTrue(result["company_api"]["contract_ready"])
        self.assertTrue(result["company_api"]["api_ready"])
        self.assertTrue(result["read_only"])

    def test_new_progress_contract_keeps_percent_with_incomplete_source_and_rejects_bad_values(self):
        # D9/Q3: complete=false는 원천 하위 목록 미확정 표식일 뿐 percent를 막지 않는다.
        snapshot = self.envelope["result"]
        snapshot["items"][0]["progress"] = {"numerator": 2, "denominator": 5, "percent": 40, "complete": False}
        result = hud.company_queue_projection(self.envelope)
        self.assertEqual(result["records"][0]["progress"],
                         {"numerator": 2, "denominator": 5, "percent": 40, "complete": False})
        for invalid in ({"numerator": 0, "denominator": 0, "percent": 0, "complete": True},
                        {"numerator": 1, "denominator": 2, "percent": 120, "complete": False},
                        {"numerator": 1, "denominator": 2, "percent": "50", "complete": False},
                        {"numerator": 1, "denominator": 2, "percent": True, "complete": False},
                        {"numerator": 1, "denominator": 2, "percent": None, "complete": True}):
            with self.subTest(progress=invalid):
                snapshot["items"][0]["progress"] = invalid
                with self.assertRaises(ValueError):
                    hud.company_queue_projection(self.envelope)

    def test_current_bridge_only_consumes_an_explicit_envelope(self):
        context = {"state": "parent_unbound"}
        self.envelope["result"].update(api_version="queue/v1", scope="queue")
        for item in self.envelope["result"]["items"]:
            item["classification"] = None
        for payload, expected, lookup in (
                (self.envelope, "vibe-agent-workspace", ["vibe-agent-workspace"]),
                (self.envelope["result"], "vibe-request-queue", [None, None, "vibe-request-queue"])):
            with self.subTest(cli_result_unwrapped="api_version" in payload), \
                    patch.object(hud, "bound_parent", return_value=context), \
                    patch.object(hud, "attach_task_results"), \
                    patch.object(hud.shutil, "which", side_effect=lookup) as which, \
                    patch.object(hud.subprocess, "run", return_value=SimpleNamespace(
                        stdout=json.dumps(payload))) as read_cli:
                result = hud.current_task({})
            self.assertEqual(result["view"], "unified")
            self.assertEqual(read_cli.call_count, 1)
            self.assertEqual(read_cli.call_args.args[0][1:], ["queue-list", "--all", "--json"])
            self.assertEqual(which.call_args_list[0].args, ("vibe-agent-workspace",))
            self.assertEqual(which.call_args.args, (expected,))
            self.assertEqual(read_cli.call_args.args[0][0], expected)
            self.assertFalse(result["queue_api"]["api_ready"])
            self.assertEqual(result["queue_api"]["operation"], "queue-list")


class UnifiedQueueProjectionTests(unittest.TestCase):
    def test_bar_keeps_original_stage_and_server_order_in_one_read(self):
        stages = ["intake", "requirements", "plan", "test_design", "implement", "verify", "report"]
        workflow = {"definition_id": "common-workflow", "version": 1, "execution_binding": False,
                    "stages": [{"id": key, "label": key} for key in stages]}
        items = [{"id": key, "classification": "work", "business_workflow": workflow,
                  "business_current_stage": {"id": "requirements"}, "execution_status": "queued",
                  "manual_priority": "first" if key == 39 else None, "urgent": key == 20, "important": key == 1}
                 for key in (39, 20, 1)]
        payload = {"api_version": "queue/v1", "api_ready": True, "scope": "queue",
                   "items": items, "ordering": {"mode": "tree"}}
        with patch.object(hud, "bound_parent", side_effect=AssertionError), \
                patch.object(hud, "dashboard", side_effect=AssertionError), \
                patch.object(hud, "rpc", side_effect=AssertionError), \
                patch.object(hud, "attach_task_results", side_effect=AssertionError), \
                patch.object(hud.shutil, "which", return_value="vibe-agent-workspace"), \
                patch.object(hud.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps(payload))) as cli:
            rows = hud.bar_queue(4)["records"]
        self.assertEqual(cli.call_args.args[0], ["vibe-agent-workspace", "queue-list", "--all", "--json"])
        self.assertEqual(cli.call_count, 1)
        self.assertEqual([row["id"] for row in rows], [39, 20, 1])
        self.assertEqual(rows[0]["business_workflow"], workflow)
        self.assertEqual(rows[0]["business_current_stage"], {"id": "requirements"})
        self.assertEqual(rows[0]["execution_status"], "queued")

    def test_P0_A_old_scope_cannot_publish_after_parent_change(self):
        with tempfile.TemporaryDirectory() as directory:
            socket = Path(directory) / "mock.sock"
            socket.touch()
            generation = socket.stat().st_ino
            path = socket.with_suffix(f".vibe-subagents-{generation}-view.json")
            receipt = path.with_suffix(".observation.json")
            view = dict(pane_id="view", terminal_id="v", tab_id="tab", workspace_id="ws")
            parent = dict(view, pane_id="parent", terminal_id="p", cwd=directory,
                          agent="claude", agent_session=None)
            scope = dict(view_pid=os.getppid(), view_pane="view", parent_pane="parent",
                         view_terminal="v", parent_terminal="p", socket_generation=generation,
                         parent_cli_pids=[42], parent_stamp="claude", parent_session=None, api_url="")

            def rpc(method, pane_id):
                if method == "pane.get":
                    return {"pane": dict(view if pane_id == "view" else parent)}
                self.assertEqual(method, "pane.process_info")
                pid = os.getppid() if pane_id == "view" else 42
                return {"process_info": {"shell_pid": 42, "foreground_processes": [
                    {"pid": pid, "name": parent["agent"], "cwd": directory}]}}

            def save():
                temp = path.with_suffix(".tmp")
                temp.write_text(json.dumps(scope))
                temp.chmod(0o600)
                temp.replace(path)
                return dict(scope, scope_inode=path.stat().st_ino)

            identity = hud.identity
            payload = {"api_version": "queue/v1", "scope": "queue", "api_ready": True,
                       "include_history": False, "ordering": {"mode": "hierarchy_preorder"}, "items": []}
            with patch.dict(os.environ, HERDR_SOCKET_PATH=str(socket)), patch.object(hud, "rpc", rpc), \
                    patch.object(hud, "identity", lambda pane: identity(pane, rpc)), \
                    patch.object(hud, "process_stamp", lambda pid: parent["agent"]), \
                    patch.object(hud.shutil, "which", return_value="vibe-agent-workspace"), \
                    patch.object(hud.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps(payload))) as cli:
                old = save()
                self.assertTrue(hud.current_task(old)["parent_unbound"])
                self.assertEqual(cli.call_args.args[0][1:], ["queue-list", "--all", "--json"])
                parent.update(agent="codex")
                self.assertEqual(hud.finish_observation(old, {"state": "observed"})["state"], "unconnected")
                self.assertFalse(receipt.exists())
                for letter in ("a", "b"):
                    native = f"{letter * 8}-1234-1234-1234-123456789abc"
                    parent.update(agent="codex", agent_session=dict(agent="codex", kind="id",
                                  source="herdr:codex", value=native))
                    with self.assertRaises(hud.ScopeError):
                        hud.current_task(old)
                    self.assertEqual(hud.finish_observation(old, {"state": "observed"})["state"], "unconnected")
                    scope.update(parent_session=parent["agent_session"], parent_stamp="codex")
                    current = save()
                    result = hud.current_task(current)
                    self.assertEqual((result["state"], result["total"], result["read_only"]), ("observed", 0, True))
                    self.assertEqual(cli.call_args.args[0][1:], ["queue-list", "--all", "--tool", "codex",
                                                              "--conversation-id", native, "--json"])
                    self.assertEqual(hud.finish_observation(current, result)["state"], "observed")
                    before = receipt.read_bytes()
                    self.assertEqual(hud.finish_observation(old, {"state": "failed"})["state"], "unconnected")
                    self.assertEqual(receipt.read_bytes(), before)
                    self.assertEqual(receipt.stat().st_mode & 0o777, 0o600)
                    old = current
                with patch.object(hud, "attach_task_results", side_effect=lambda *_: parent.update(agent_session=None)):
                    with self.assertRaises(hud.ScopeError):
                        hud.current_task(current)
                parent["agent_session"] = scope["parent_session"]
                path.chmod(0o644)
                self.assertEqual(hud.finish_observation(current, result)["state"], "unconnected")
                self.assertEqual(receipt.read_bytes(), before)

    def setUp(self):
        self.items = [
            {"id": 2, "title": "업무 메타 없는 업무", "classification": "work", "metadata_present": False,
             "business_status": None, "business_workflow": None, "business_current_stage": None,
             "execution_status": "running", "phase": "implement", "owner": {"tool": "codex", "conversation_id": "original"},
             "source": {"kind": "request"}, "version": "v2", "display_depth": 0, "parent_queue_id": None},
            {"id": 6, "title": "업무 메타 있는 개인", "classification": "personal", "metadata_present": True,
             "business_status": "condition_wait", "execution_status": "queued", "phase": None,
             "business_workflow": {"stages": [{"id": "intake", "label": "접수"}, {"id": "local_verify", "label": "검증"}]},
             "business_current_stage": {"id": "local_verify"},
             "business_stage_statuses": [{"id": "intake", "status": "completed"}]},
            {"id": 1, "title": "분류 미설정", "classification": None, "metadata_present": False,
             "business_status": None, "business_workflow": None, "business_current_stage": None,
             "parent_queue_id": 6, "parent_title": "업무 메타 있는 개인", "display_depth": 1,
             "display_parent_queue_id": 6, "display_parent_hidden": False,
             "ancestor_context": [{"id": 6, "title": "업무 메타 있는 개인", "visible": True}]},
        ]
        self.envelope = {"ok": True, "result": {"api_version": "queue/v1", "scope": "queue", "api_ready": False,
                                                "items": self.items, "ordering": {"mode": "hierarchy_preorder"},
                                                "include_history": False}}

    def test_mixed_single_source_metadata_and_execution_remain_independent(self):
        # SCN-ALL-PROJECTION-01: 분류와 무관한 선택 메타와 서버 원값을 보존한다.
        before = json.dumps(self.envelope, sort_keys=True)
        result = hud.queue_projection(self.envelope)
        self.assertEqual([row["id"] for row in result["records"]], [2, 6, 1])
        self.assertEqual([row["classification"] for row in result["records"]], ["work", "personal", None])
        self.assertEqual((result["view"], result["read_only"], result["binding"]), ("unified", True, None))
        self.assertEqual(result["ordering"], self.envelope["result"]["ordering"])
        for row, item in zip(result["records"], self.items):
            for key, value in item.items():
                self.assertEqual(row[key], value)
        general, business, unset = result["records"]
        for row in (general, unset):
            self.assertEqual((row["state"], row["stage"], row["business_status_label"], row["workflow_flow"]), (None, None, None, []))
        self.assertEqual((general["execution_status"], general["phase"]), ("running", "implement"))
        self.assertEqual((business["state"], business["stage"]), ("조건 대기", "local_verify"))
        self.assertEqual(business["workflow_flow"], [{"id": "intake", "label": "접수", "state": "completed"},
                                                    {"id": "local_verify", "label": "검증", "state": "current"}])
        self.assertEqual(json.dumps(self.envelope, sort_keys=True), before)

    def test_general_only_and_empty_are_observed_without_business_inference(self):
        for items, expected_ids in [([self.items[0], self.items[2]], [2, 1]), ([], [])]:
            with self.subTest(ids=expected_ids):
                self.envelope["result"]["items"] = items
                result = hud.queue_projection(self.envelope)
                self.assertEqual(result["state"], "observed")
                self.assertEqual([row["id"] for row in result["records"]], expected_ids)
                self.assertEqual(result["total"], len(expected_ids))
                self.assertFalse(result["queue_api"]["api_ready"])

    def test_wrong_version_or_scope_is_rejected_without_company_fallback(self):
        for key, value in [("api_version", "company-queue/v1"), ("api_version", "queue/v2"), ("scope", "company")]:
            with self.subTest(key=key, value=value):
                invalid = json.loads(json.dumps(self.envelope))
                invalid["result"][key] = value
                with self.assertRaisesRegex(ValueError, "version or scope unavailable"):
                    hud.queue_projection(invalid)


class IdentityTests(unittest.TestCase):
    def setUp(self):
        self.pane = {"pane_id": "w1:p2", "terminal_id": "terminal-a", "agent": "codex",
                     "agent_session": {"source": "herdr:codex", "agent": "codex", "kind": "id",
                                       "value": "11111111-1111-4111-8111-111111111111"}}

    def call(self, method, **params):
        if method == "pane.process_info":
            return {"process_info": {"shell_pid": 12,
                                      "foreground_processes": [{"name": "codex", "pid": 34}]}}
        return {"pane": self.pane}

    def test_missing_native_ref_and_partial_id_rejected(self):
        for ref in (None, {**self.pane["agent_session"], "value": "11111111"},
                    {**self.pane["agent_session"], "source": "title"}):
            with self.subTest(ref=ref), self.assertRaises(ValueError):
                hud.identity({**self.pane, "agent_session": ref}, self.call)

    def test_exact_native_identity_requires_pane_process_ancestry(self):
        with patch.object(hud, "process_stamp", return_value="stamp"), patch.object(
                hud.subprocess, "run", return_value=SimpleNamespace(stdout="12")):
            identity = hud.identity(self.pane, self.call)
            self.assertEqual(identity, ("codex", self.pane["agent_session"]["value"], 34, "stamp"))
        with patch.object(hud, "process_stamp", return_value="stamp"), patch.object(
                hud.subprocess, "run", return_value=SimpleNamespace(stdout="1")):
            with self.assertRaises(ValueError):
                hud.identity(self.pane, self.call)

    def test_recycled_pid_or_other_conversation_rejected(self):
        module = SimpleNamespace(state_directory=lambda env: Path("/unused"),
                                 session_path=lambda *args: Path("/unused"),
                                 load_state=lambda *args: {"agents": {}, "parent": "unknown", "complete": False},
                                 request_label=lambda *args: "", truncate=lambda text, width: text)
        with patch.object(hud, "identity", return_value=("codex", "native", 34, "original")):
            with patch.object(hud, "process_stamp", return_value="recycled"):
                with self.assertRaises(ValueError):
                    hud.label(self.pane, module, self.call)
            replacement = {"pane": {**self.pane, "terminal_id": "other"}}
            with self.assertRaises(ValueError):
                hud.label(self.pane, module, lambda *args, **kwargs: replacement)

    def test_no_native_mapping_reports_unknown_with_expiry_only(self):
        with tempfile.NamedTemporaryFile() as sock:
            calls = []
            def call(method, **params):
                calls.append((method, params))
                return {"panes": [{"pane_id": "w1:p2", "agent": "codex"}]} if method == "pane.list" else {}
            with patch.dict(os.environ, {"HERDR_ACTIVE_WORKSPACE_ID": "w1", "HERDR_SOCKET_PATH": sock.name}):
                with patch.object(hud, "rpc", side_effect=call):
                    hud.refresh()
            method, params = calls[-1]
            self.assertEqual(method, "pane.report_metadata")
            self.assertEqual(params["tokens"], {"hud": "HUD 미연결"})
            self.assertEqual(params["ttl_ms"], 15000)
            self.assertNotIn("state", params)


class BarToggleTests(unittest.TestCase):
    """Native calls and socket-kind checks are doubled; no real socket or pane."""

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="ht-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        (self.root / "herdr.sock").write_text("socket-kind double")
        socket_double = self.root / "socket-kind.bash"
        socket_double.write_text('''test() {
  if [[ $# == 2 && "$1" == -S ]]; then
    builtin test -f "$2"
  else
    builtin test "$@"
  fi
}
''')
        self.runner = self.root / ".config/herdr/vibe-herdr"
        self.plugin = self.root / "repo/herdr/plugins/top-alert"
        self.plugin.mkdir(parents=True)
        self.release = self.plugin / "../../runtime/target/release/vibe-herdr"
        for executable in (self.runner, self.release):
            executable.parent.mkdir(parents=True, exist_ok=True)
            executable.write_text("#!" + sys.executable + "\n" + '''
import json, os, sys
from pathlib import Path
with (Path(os.environ["HOME"]) / "calls.jsonl").open("a") as out:
    out.write(json.dumps(["runner", *sys.argv[1:]]) + "\\n")
print(json.dumps({"status":"reused", "pane_id":"w2:p3"}))
''')
            executable.chmod(0o755)
        binary = self.root / "bin/herdr"
        binary.parent.mkdir()
        binary.write_text("#!" + sys.executable + "\n" + '''
import json, os, sys
from pathlib import Path
root = Path(os.environ["HOME"])
args = sys.argv[1:]
log = root / "calls.jsonl"
with log.open("a") as out:
    out.write(json.dumps(["herdr", *args]) + "\\n")
fixture = json.loads((root / "fixture.json").read_text())
case = fixture["case"]
parent = {"pane_id":"w2:p1", "tab_id":"w2:t1", "workspace_id":"w2", "terminal_id":"parent", "agent":"codex"}
bar = {"pane_id":"w2:p3", "tab_id":"w2:t1", "workspace_id":"w2", "terminal_id":"bar", "label":"현재 상태 · TUI", "agent":None}
if args[:2] == ["pane", "get"]:
    pane = dict(bar)
    if case == "terminal_changed" and args[2] == "w2:p3":
        pane["terminal_id"] = "replacement"
    result = {"pane":pane}
elif args[:2] == ["pane", "list"]:
    panes = [] if case == "wrong_tab" else [parent]
    if case not in ("empty", "wrong_tab"):
        panes.append(bar)
    if case == "duplicate":
        panes.append({**bar, "pane_id":"w2:p4", "terminal_id":"second"})
    panes.append({**bar, "pane_id":"w2:p9", "tab_id":"w2:t9"})
    result = {"panes":panes}
elif args[:2] == ["pane", "process-info"]:
    pane = args[args.index("--pane") + 1]
    calls = [json.loads(line) for line in log.read_text().splitlines()]
    count = calls.count(["herdr", *args])
    executable = fixture["runner"] if case != "foreign_binary" else str(root / "foreign")
    pid = 102 if case == "pid_changed" and count > 1 else 101
    processes = [{"name":"vibe-herdr", "argv":[executable,"view"], "pid":pid}] if pane != "w2:p1" else []
    result = {"process_info":{"foreground_processes":processes}}
elif args[:2] == ["pane", "layout"]:
    result = {"layout":{"tab_id":"w2:t1", "zoomed":False, "area":{"x":0,"y":0,"width":100,"height":40},
        "splits":[{"id":"split_0_root","direction":"down"}],
        "panes":[{"pane_id":"w2:p1","rect":{"x":0,"y":0,"width":100,"height":30}},
                 {"pane_id":"w2:p3","rect":{"x":0,"y":30,"width":90 if case == "bad_layout" else 100,"height":10}}]}}
elif args[:3] == ["plugin", "pane", "close"]:
    result = {"closed":True}
else:
    raise SystemExit("Unexpected native call: " + repr(args))
print(json.dumps({"result":result}))
''')
        binary.chmod(0o755)
        self.env = {**os.environ, "HOME": str(self.root), "PATH": str(binary.parent) + os.pathsep + os.environ["PATH"],
                    "BASH_ENV": str(socket_double),
                    "HERDR_PLUGIN_ROOT": str(self.plugin), "HERDR_SOCKET_PATH": str(self.root / "herdr.sock"),
                    "HERDR_PANE_ID": "w2:p1", "HERDR_TAB_ID": "w2:t1", "HERDR_WORKSPACE_ID": "w2",
                    "HERDR_PLUGIN_CONTEXT_JSON": json.dumps({"pane_id":"w2:p1", "tab_id":"w2:t1"})}

    def invoke(self, case, mode=None, **environment):
        (self.root / "fixture.json").write_text(json.dumps({"case":case, "runner":str(self.runner)}))
        log = self.root / "calls.jsonl"
        log.write_text("")
        args = ["bash", str(HERDR.parent / "bin/herdr-bar-control.sh")]
        if mode:
            args.append(mode)
        result = subprocess.run(args, env={**self.env, **environment}, capture_output=True, text=True, timeout=10)
        calls = [json.loads(line) for line in log.read_text().splitlines()]
        self.assertFalse(any("w2:p1" in call or "session" in call for call in calls), calls)
        return result, calls

    def test_TOGGLE_01_missing_tui_uses_exact_existing_ensure_argv(self):
        for mode in (None, "ensure"):
            with self.subTest(mode=mode):
                result, calls = self.invoke("empty", mode)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual([call for call in calls if call[0] == "runner"],
                                 [["runner", "bar", "ensure", "--tab", "w2:t1"]])
                self.assertFalse(any(call[:3] == ["herdr", "plugin", "pane"] for call in calls))

    def test_TOGGLE_02_only_verified_status_pane_closes_or_reuses(self):
        for mode in (None, "ensure"):
            with self.subTest(mode=mode):
                result, calls = self.invoke("single", mode)
                self.assertEqual(result.returncode, 0, result.stderr)
                mutations = [call for call in calls if call[0] == "runner" or call[:4] == ["herdr", "plugin", "pane", "close"]]
                expected = [["runner", "bar", "ensure", "--tab", "w2:t1"]] if mode else [["herdr", "plugin", "pane", "close", "w2:p3"]]
                self.assertEqual(mutations, expected)
                self.assertFalse(any("resize" in call or "--relaunch" in call or "w2:p9" in call for call in calls))

    def test_TOGGLE_03_uncertain_identity_or_layout_creates_and_closes_nothing(self):
        for case in ("wrong_tab", "duplicate", "terminal_changed", "pid_changed", "bad_layout", "foreign_binary"):
            for mode in (None, "ensure"):
                with self.subTest(case=case, mode=mode):
                    result, calls = self.invoke(case, mode)
                    self.assertEqual(result.returncode, 2, result.stderr)
                    self.assertIn("prefix+i", result.stderr)
                    self.assertFalse(any(call[0] == "runner" or call[:4] == ["herdr", "plugin", "pane", "close"] for call in calls))

    def test_TOGGLE_03_missing_or_conflicting_context_has_no_native_effect(self):
        for env in ({"HERDR_PLUGIN_CONTEXT_JSON":"{}"}, {"HERDR_TAB_ID":"wrong"}, {"HERDR_WORKSPACE_ID":"wrong"}, {"HERDR_SOCKET_PATH":str(self.root / "missing.sock")}):
            with self.subTest(env=env):
                result, calls = self.invoke("empty", **env)
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertFalse(any(call[0] == "runner" or call[:4] == ["herdr", "plugin", "pane", "close"] for call in calls))

    def test_TOGGLE_04_manifest_keys_runner_and_install_links_agree(self):
        config = tomllib.loads((HERDR / "config.toml").read_text())
        plugin = tomllib.loads((HERDR / "plugins/top-alert/herdr-plugin.toml").read_text())
        keys = {entry["key"]: entry for entry in config["keys"]["command"]}
        for key in ("prefix+i", "prefix+ㅑ"):
            self.assertEqual((keys[key]["type"], keys[key]["command"]), ("plugin_action", "vibe.top-alert.toggle-bar"))
        actions = {entry["id"]: entry["command"] for entry in plugin["actions"]}
        self.assertEqual(actions["toggle-bar"], ["bash", "../../../bin/herdr-bar-control.sh"])
        self.assertEqual(actions["bar"], ["bash", "../../../bin/herdr-bar-control.sh", "ensure"])
        panes = {entry["id"]: entry["command"] for entry in plugin["panes"]}
        self.assertEqual(panes["popup"][-1], 'exec "$HOME/.config/herdr/vibe-herdr" status-popup')
        self.assertEqual(panes["tui"], ["bash", "-c", 'exec "$HOME/.config/herdr/vibe-herdr" view'])
        declaration = (HERDR.parent / "manifests/common.conf").read_text()
        self.assertIn('"herdr_config|.config/herdr/bar-control.sh|bin/herdr-bar-control.sh"', declaration)
        self.assertIn('"herdr_config|.config/herdr/vibe-herdr|herdr/runtime/target/release/vibe-herdr"', declaration)
        self.assertEqual((HERDR / "plugins/top-alert/../../../bin/herdr-bar-control.sh").resolve(), HERDR.parent / "bin/herdr-bar-control.sh")


class TaskResultTests(unittest.TestCase):
    def test_TASK_RESULT_01_latest_result_is_shown_in_detail_and_failures_keep_queue_view(self):
        # Given: a projected queue with two tasks and a results service answering only for #21.
        result = {"records": [{"id": 21, "user_report": {"next_action": "배포"}}, {"id": 5}]}
        answer = {"ok": True, "result": {"items": {"21": [{"outcome": "success", "summary": "배포 완료", "revision": 2}], "5": []}}}
        sent = []

        # When: results are attached, then a service failure and an older service are simulated.
        hud.attach_task_results(result, 1.0, post=lambda packet: sent.append(packet) or answer)
        broken = {"records": [{"id": 21}]}
        hud.attach_task_results(broken, 1.0, post=lambda packet: (_ for _ in ()).throw(OSError("down")))
        older = {"records": [{"id": 21}]}
        hud.attach_task_results(older, 1.0, post=lambda packet: {"ok": False, "error": "unknown results operation"})

        # Then: only the read-only lookup is sent, #21 shows its latest result, and failures change nothing else.
        self.assertEqual(sent, [{"operation": "by-queue", "queue_ids": [21, 5]}])
        self.assertEqual(result["records"][0]["user_report"], {"next_action": "배포", "latest_result": "성공 · 배포 완료 (판본 2)"})
        self.assertNotIn("user_report", result["records"][1])
        self.assertEqual(result["results_lookup"], "observed")
        self.assertEqual((broken["results_lookup"], broken["records"]), ("unavailable", [{"id": 21}]))
        self.assertEqual((older["results_lookup"], older["records"]), ("unavailable", [{"id": 21}]))


if __name__ == "__main__":
    unittest.main()
