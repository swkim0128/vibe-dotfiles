"""Display-only bridge from Herdr's native identity to the existing dashboard HUD."""

import fcntl
import importlib.util
import hashlib
import json
import os
import re
import shlex
import socket
import shutil
import subprocess
import tempfile
import time
import sys
import unicodedata
import urllib.parse
import urllib.request
from collections import Counter
from datetime import datetime
from pathlib import Path


def rpc(method, **params):
    path = os.environ.get("HERDR_SOCKET_PATH")
    if not path:
        raise ValueError("no Herdr socket context")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(0.3)
        client.connect(path)
        client.sendall((json.dumps({"id": "vibe-display", "method": method,
                                    "params": params}) + "\n").encode())
        raw = bytearray()
        while b"\n" not in raw and len(raw) < 1048576:
            chunk = client.recv(65536)
            if not chunk:
                break
            raw.extend(chunk)
        response = json.loads(raw)
        if "error" in response:
            raise ValueError("Herdr API rejected display request")
        return response["result"]


class MissingProducer(ValueError):
    """No dashboard hook is registered. Ambiguous registrations remain errors."""


def dashboard_script():
    configured = os.environ.get("VIBE_DASHBOARD_HUD_SCRIPT")
    if configured:
        script = Path(configured).expanduser()
    else:
        # Locate the installed producer from the user's actual hook registration.
        # This discovers code, never a conversation from cwd/title/recency.
        settings = Path.home() / ".codex/hooks.json"
        try:
            hooks = json.loads(settings.read_text()).get("hooks", {})
        except FileNotFoundError as exc:
            raise MissingProducer("HUD producer not installed") from exc
        scripts = set()
        for groups in hooks.values():
            for group in groups:
                for hook in group.get("hooks", []):
                    for word in shlex.split(hook.get("command", "")):
                        if Path(word).name in ("vibe-dashboard-hook.sh", "vibe-dashboard-hook.py"):
                            scripts.add(Path(word).expanduser().resolve().with_name("hud_state.py"))
        if not scripts:
            raise MissingProducer("HUD producer not installed")
        if len(scripts) != 1:
            raise ValueError("HUD producer not uniquely installed")
        script = scripts.pop()
    return script


def dashboard_port():
    try:
        script = dashboard_script()
    except MissingProducer:
        # Read only the explicit local HTTP port. Never import an unregistered
        # producer, guess a default or use the storage endpoint.
        import stat
        import tomllib

        port = os.environ.get("VIBE_DASHBOARD_PORT")
        if port:
            port = int(port)
        else:
            path = Path(os.environ.get("VIBE_DASHBOARD_CONFIG") or
                        Path.home() / ".config/vibe-dashboard/config.toml").expanduser()
            with path.open("rb") as handle:
                meta = os.fstat(handle.fileno())
                if not stat.S_ISREG(meta.st_mode) or meta.st_uid != os.getuid() or meta.st_mode & 0o022:
                    raise ValueError("unsafe dashboard config")
                port = tomllib.load(handle).get("port")
        if type(port) is not int or not 0 < port < 65536:
            raise ValueError("invalid dashboard HTTP port")
        return port
    sys.path.insert(0, str(script.resolve().parents[1]))
    from vibe_dashboard.config import load
    return load()["port"]


def dashboard():
    script = dashboard_script()
    spec = importlib.util.spec_from_file_location("herdr_dashboard_hud", script)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    from vibe_dashboard.config import load
    module.configure(load())
    return module


def process_stamp(pid):
    result = subprocess.run(["ps", "-p", str(pid), "-o", "lstart=", "-o", "comm="],
                            capture_output=True, text=True, check=True, timeout=0.3)
    if not result.stdout.strip():
        raise ValueError("CLI ended")
    return result.stdout.strip()


def official_ref(pane):
    ref = pane.get("agent_session") or {}
    harness = pane.get("agent")
    native = ref.get("value", "")
    expected_sources = (f"herdr:{harness}", "herdr:antigravity_cli") if harness == "agy" else (f"herdr:{harness}",)
    if (harness not in ("codex", "claude", "agy") or ref.get("agent") != harness
            or ref.get("kind") != "id" or not re.fullmatch(r"[0-9a-fA-F-]{36}", native)
            or ref.get("source") not in expected_sources):
        raise ValueError("official full native identity missing")
    return harness, native


def identity(pane, call=rpc):
    harness, native = official_ref(pane)
    info = call("pane.process_info", pane_id=pane["pane_id"])["process_info"]
    processes = [p for p in info["foreground_processes"]
                 if Path(p.get("name", "")).name == harness]
    if len(processes) != 1:
        raise ValueError("foreground CLI is not unique")
    pid = processes[0]["pid"]
    stamp = process_stamp(pid)
    cursor = pid
    for _ in range(32):
        if cursor == info["shell_pid"]:
            break
        parent = subprocess.run(["ps", "-p", str(cursor), "-o", "ppid="],
                                capture_output=True, text=True, check=True, timeout=0.3)
        cursor = int(parent.stdout.strip())
        if cursor <= 1:
            raise ValueError("CLI outside pane ancestry")
    else:
        raise ValueError("pane ancestry exceeded bound")
    return harness, native, pid, stamp


def label(pane, module, call=rpc):
    harness, native, pid, stamp = identity(pane, call)
    directory = module.state_directory(os.environ)
    obj = module.load_state(module.session_path(directory, harness, native), harness, native)
    if obj.get("updated_at"):
        age = (datetime.now().astimezone() - datetime.fromisoformat(obj["updated_at"])).total_seconds()
        if age < 0 or age > 60:
            raise ValueError("HUD snapshot stale")
    running = [agent for agent in obj["agents"].values() if agent["status"] == "running"]
    known = obj["complete"] and all(a["status"] != "unknown" for a in obj["agents"].values())
    text = f"서브 {len(running)}" if known else "서브 미확인"
    if not known and running:
        text += f"(관측 {len(running)})"
    text += " · 부모 " + {"active": "실행", "idle": "대기", "ended": "종료"}.get(obj["parent"], "미확인")
    text += module.request_label(directory, harness, native) or " · 요청 미연결"
    # Revalidate the live occupant after storage reads; never carry a label across
    # a pane move, replacement, socket generation change or recycled CLI PID.
    current = call("pane.get", pane_id=pane["pane_id"])["pane"]
    if (current["terminal_id"] != pane["terminal_id"]
            or current.get("agent_session") != pane.get("agent_session")
            or process_stamp(pid) != stamp):
        raise ValueError("occupant changed")
    return module.truncate(text, 88)


def project_title(pane, path, cwd):
    if pane["agent"] != "codex":
        return f"{pane['agent']} · {path}"
    try:
        result = subprocess.run(["git", "-C", cwd, "branch", "--show-current"],
                                capture_output=True, text=True, check=True, timeout=0.3)
        branch = result.stdout.strip()
    except (OSError, subprocess.SubprocessError):
        branch = ""
    native = pane.get("terminal_title_stripped") or pane.get("terminal_title") or ""
    details = native.partition(" | ")[2]
    if branch and details.startswith(branch + " | "):
        details = details[len(branch) + 3:]
    model, _, task = details.partition(" | ")
    return f"{path} | {branch or '-'} | {model or '모델 미확인'} | {task or '작업 제목 미확인'}"


def refresh_paths():
    try:
        panes = rpc("pane.list")["panes"]
        home = str(Path.home())
        for pane in panes:
            if not pane.get("agent"):
                continue
            cwd = pane.get("foreground_cwd") or pane.get("cwd")
            if not cwd:
                continue
            path = "~" + cwd[len(home):] if cwd == home or cwd.startswith(home + "/") else cwd
            rpc("pane.report_metadata", pane_id=pane["pane_id"], source="vibe:project",
                agent=pane["agent"], title=project_title(pane, path, cwd),
                tokens={"project_path": path}, seq=time.time_ns(), ttl_ms=15000)
    except (OSError, ValueError, KeyError, TypeError):
        return


def refresh_status(tokens):
    try:
        workspaces = rpc("workspace.list")["workspaces"]
        for workspace in workspaces:
            rpc("workspace.report_metadata", workspace_id=workspace["workspace_id"],
                source="vibe:status", tokens=tokens, seq=time.time_ns(), ttl_ms=15000)
    except (OSError, ValueError, KeyError, TypeError):
        return


def project_names():
    config = Path(os.environ.get("XDG_CONFIG_HOME") or Path.home() / ".config") / "vibe-tools"
    config = Path(os.environ.get("VIBE_TOOLS_DIR") or config).expanduser()
    definitions = Path(os.environ.get("VIBE_TERMINAL_BACKENDS") or config / "terminal-backends.json")
    try:
        sources = json.loads(definitions.read_text())["project_mappings"]
    except (OSError, KeyError, ValueError, TypeError):
        return []
    mapped = {}
    home = str(Path.home())
    for name in sources:
        file = config / name
        if not file.is_file():
            continue
        for line in file.read_text().splitlines():
            alias, separator, fields = line.partition("|")
            alias = alias.strip()
            if not separator or not alias or alias.startswith("#") or re.fullmatch(r"[A-Z][A-Z0-9]+-\d+", alias):
                continue
            root = fields.partition("|")[0].strip().replace("${HOME}", home).replace("$HOME", home)
            path = Path(root).expanduser()
            if path.is_absolute():
                mapped.setdefault(path.resolve(), alias)
    return sorted(mapped.items(), key=lambda entry: len(entry[0].parts), reverse=True)


def sidebar_project(pane, projects):
    cwd = Path(pane.get("foreground_cwd") or pane.get("cwd") or "/").resolve()
    root = Path(pane.get("project_root") or cwd).resolve()
    return next(((path, name) for path, name in projects
                 if cwd.is_relative_to(path) or root.is_relative_to(path)),
                (root, root.name or "프로젝트 미확인"))


def short_title(text):
    return " ".join("".join(" " if unicodedata.category(char).startswith("C") else char
                            for char in str(text)).split())[:100]


def sidebar_queue_path(socket_path, generation, pane_id):
    if not re.fullmatch(r"[A-Za-z0-9:_-]+", pane_id):
        raise ValueError("invalid pane ID")
    return socket_path.with_suffix(f".vibe-sidebar-{generation}-{pane_id}.json")


def publish_sidebar_queue(socket_path, generation, parent, harness, native, records):
    path = sidebar_queue_path(socket_path, generation, parent["pane_id"])
    owned = [item for item in records if item.get("owner_tool") == harness
             and item.get("owner_conversation_id") == native and item.get("status") == "running"]
    task = ""
    if len(owned) == 1:
        item = owned[0]
        metadata = item.get("request_data") or {}
        wait = (metadata.get("control") or {}).get("wait") or {}
        state = {"external": "외부 대기", "user": "답변 대기"}.get(wait.get("kind"),
                  "의존 대기" if wait else "")
        title = short_title(metadata.get("goal") or item.get("text") or "작업명 미확인")
        task = " · ".join(part for part in (f"#{item['id']}", title, state) if part)
    temporary = None
    try:
        with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, prefix=path.name + ".",
                                         delete=False) as handle:
            temporary = Path(handle.name)
            json.dump({"terminal_id": parent["terminal_id"], "cwd": parent["cwd"],
                       "agent_session": parent["agent_session"], "at": time.time(), "task": task,
                       "ambiguous": len(owned) > 1}, handle)
        temporary.replace(path)
    finally:
        if temporary is not None:
            temporary.unlink(missing_ok=True)


def sidebar_task(pane, module, monitors, socket_path=None, generation=None):
    if pane.get("agent_status") != "working":
        return ""
    fallback = ""
    # A native title is display text only; it never supplies a role or identity.
    title = pane.get("terminal_title_stripped") or pane.get("terminal_title") or ""
    if pane.get("agent") == "codex" and len(title.split(" | ")) == 4:
        task = title.rsplit(" | ", 1)[1].strip()
        if task not in ("작업 미확인", "작업 제목 미확인", "모델 미확인") and not re.fullmatch(
                r"[0-9a-fA-F]{8}(?:-[0-9a-fA-F]{4}){3}-[0-9a-fA-F]{12}", task):
            fallback = short_title(task)
    if not pane.get("foreground_cwd") or pane["foreground_cwd"] != pane["cwd"]:
        return fallback
    try:
        harness, native = official_ref(pane)
    except ValueError:
        return fallback
    if socket_path is not None:
        try:
            path = sidebar_queue_path(socket_path, generation, pane["pane_id"])
            with path.open("rb") as source:
                cached = json.loads(source.read(8192))
            if (0 <= time.time() - cached["at"] <= 15
                    and all(cached[key] == pane[key] for key in ("terminal_id", "cwd", "agent_session"))):
                if cached.get("task") or cached.get("ambiguous"):
                    return cached.get("task") or fallback
        except (OSError, KeyError, ValueError, TypeError):
            pass
    if module is None:
        return fallback
    directory = module.state_directory(os.environ)
    digest = hashlib.sha256(native.encode()).hexdigest()
    matches = set()
    for scope in ("work", "personal"):
        try:
            relay = module.read_json(directory / "requests" / f"{harness}-{digest}-{scope}.json")
            age = (datetime.now().astimezone() - datetime.fromisoformat(relay["updated_at"])).total_seconds()
            if (relay.get("schema"), relay.get("scope"), relay.get("harness"), relay.get("session_id"),
                relay.get("observation_status")) != (1, scope, harness, native, "watching") or not 0 <= age <= 30:
                continue
            current = relay["current"]
            if not isinstance(current, list) or not current:
                continue
            if scope not in monitors:
                monitors[scope] = None
                monitors[scope] = module.read_json(directory.parent / "tracking" / scope / "monitor.json")
            monitor = monitors.get(scope)
            if not monitor or monitor.get("scope") != scope or monitor.get("revision") != relay.get("revision"):
                continue
            for task in monitor["tasks"]:
                for assignment in task.get("assignments", []):
                    rid = assignment.get("current_request_id")
                    if (assignment.get("session_id"), assignment.get("harness")) != (native, harness) or rid not in current:
                        continue
                    request = task["requests"].get(rid)
                    if not request or request.get("status") in ("done", "withdrawn"):
                        continue
                    title = short_title(task.get("title") or "작업명 미확인")
                    matches.add((task["task_id"], rid, title, request.get("status")))
        except (OSError, ValueError, KeyError, TypeError, AttributeError):
            continue
    if len(matches) != 1:
        return fallback
    task_id, _, title, state = matches.pop()
    return " · ".join(part for part in (task_id, title, "대기" if state in ("waiting", "blocked") else "") if part)


def refresh_sidebar(snapshot):
    socket_path = Path(os.environ["HERDR_SOCKET_PATH"])
    generation = snapshot["generation"]
    projects = project_names()
    monitors = {}
    workspace = os.environ.get("HERDR_ACTIVE_WORKSPACE_ID")
    panes = snapshot["panes"]
    project_by_pane = {pane["pane_id"]: sidebar_project(pane, projects) for pane in panes}
    codex_count = Counter(project_by_pane[pane["pane_id"]][0] for pane in panes
                          if pane["agent"] == "codex")
    try:
        module = dashboard() if any(pane.get("agent_session") for pane in panes) else None
    except (OSError, ValueError, KeyError, TypeError, ImportError, RuntimeError):
        module = None
    for pane in panes:
        project_path, project_name = project_by_pane[pane["pane_id"]]
        role = pane.get("sidebar_role")
        tokens = {"project_name": project_name,
                  "sidebar_task": sidebar_task(pane, module, monitors, socket_path, generation)}
        if pane["agent"] != "codex":
            tokens.update(sidebar_title=role or "역할 미지정", sidebar_context=project_name)
        elif codex_count[project_path] == 1:
            tokens.update(sidebar_title=project_name, sidebar_context="")
        else:
            title = (pane.get("terminal_title_stripped") or pane.get("terminal_title")
                     or pane.get("title") or "")
            try:
                _, native = official_ref(pane)
                identity = native[-12:]
            except ValueError:
                identity = pane["pane_id"]
            tokens.update(sidebar_title=role or short_title(title) or "제목 미확인",
                          sidebar_context=f"{identity} · {project_name}")
        if pane["workspace_id"] == workspace:
            try:
                tokens["hud"] = (label(pane, module) if module else "HUD 연결 미확인") if pane.get("agent_session") else "HUD 미연결"
            except (OSError, ValueError, KeyError, TypeError, ImportError, RuntimeError, subprocess.SubprocessError):
                tokens["hud"] = "HUD 연결 미확인"
        if socket_path.stat().st_ino != generation:
            return
        rpc("pane.report_metadata", pane_id=pane["pane_id"], source="vibe:display", agent=pane["agent"],
            tokens=tokens, seq=time.time_ns(), ttl_ms=15000)


def refresh():
    workspace = os.environ.get("HERDR_ACTIVE_WORKSPACE_ID")
    if not workspace:
        return
    try:
        socket_path = Path(os.environ["HERDR_SOCKET_PATH"])
        generation = socket_path.stat().st_ino
        panes = rpc("pane.list", workspace_id=workspace)["panes"]
        module = None
        for pane in panes:
            if not pane.get("agent"):
                continue
            text = "HUD 미연결"
            if pane.get("agent_session"):
                try:
                    module = module or dashboard()
                    text = label(pane, module)
                except (OSError, ValueError, KeyError, TypeError, ImportError,
                        RuntimeError, subprocess.SubprocessError):
                    text = "HUD 연결 미확인"
            if socket_path.stat().st_ino != generation:
                return
            rpc("pane.report_metadata", pane_id=pane["pane_id"], source="vibe:display",
                tokens={"hud": text}, seq=time.time_ns(), ttl_ms=15000)
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
        # Existing metadata expires; no false zero or semantic state update.
        return


class ScopeError(ValueError):
    pass


def bound_parent(scope):
    """Verify the official parent and this exact TUI before reading private state."""
    scope["_phase"] = "herdr_scope"
    socket_path = Path(os.environ["HERDR_SOCKET_PATH"])
    generation = socket_path.stat().st_ino
    view = rpc("pane.get", pane_id=scope["view_pane"])["pane"]
    parent = rpc("pane.get", pane_id=scope["parent_pane"])["pane"]
    if os.getppid() != scope["view_pid"]:
        raise ScopeError("not this TUI process")
    view_info = rpc("pane.process_info", pane_id=scope["view_pane"])["process_info"]
    if not any(process.get("pid") == scope["view_pid"]
               for process in view_info["foreground_processes"]):
        raise ScopeError("TUI process outside bound pane")
    if (generation != scope["socket_generation"]
            or view["terminal_id"] != scope["view_terminal"]
            or parent["terminal_id"] != scope["parent_terminal"]
            or parent["tab_id"] != view["tab_id"]
            or parent["workspace_id"] != view["workspace_id"]):
        raise ScopeError("TUI scope changed")
    if parent.get("agent_session") != scope["parent_session"]:
        raise ScopeError("parent conversation changed")
    if not parent.get("agent_session"):
        info = rpc("pane.process_info", pane_id=scope["parent_pane"])["process_info"]
        pids = [p["pid"] for p in info["foreground_processes"]
                if Path(p.get("name", "")).name == parent.get("agent")]
        if (parent.get("agent") not in ("codex", "claude", "agy") or len(pids) != 1
                or pids != scope["parent_cli_pids"] or process_stamp(pids[0]) != scope["parent_stamp"]):
            raise ScopeError("unbound parent process changed")
        return {"state": "parent_unbound"}
    scope["_phase"] = "parent_identity"
    try:
        harness, native, pid, stamp = identity(parent)
    except (ValueError, OSError, subprocess.SubprocessError) as error:
        raise ScopeError("official parent identity unavailable") from error
    if (harness not in ("codex", "claude", "agy") or pid not in scope["parent_cli_pids"]
            or stamp != scope["parent_stamp"]):
        raise ScopeError("parent AI process changed")
    binding = [native, pid, stamp]
    if scope.get("binding") is not None and scope["binding"] != binding:
        raise ScopeError("parent process recycled")
    return socket_path, generation, view, parent, harness, native, pid, stamp, binding


def recheck_parent(scope, context):
    socket_path, generation, view, parent, harness, native, pid, stamp, _ = context
    scope["_phase"] = "herdr_recheck"
    current = rpc("pane.get", pane_id=scope["parent_pane"])["pane"]
    current_view = rpc("pane.get", pane_id=scope["view_pane"])["pane"]
    if (socket_path.stat().st_ino != generation
            or current.get("agent_session") != parent.get("agent_session")
            or current.get("cwd") != parent.get("cwd")
            or current["terminal_id"] != parent["terminal_id"]
            or current["tab_id"] != view["tab_id"]
            or current["workspace_id"] != view["workspace_id"]
            or current_view["terminal_id"] != view["terminal_id"]
            or current_view["tab_id"] != view["tab_id"]
            or identity(current) != (harness, native, pid, stamp)):
        raise ScopeError("TUI occupant changed during read")


def subagents(scope):
    """Read lifecycle observations only for an explicitly bound TUI instance."""
    context = bound_parent(scope)
    if isinstance(context, dict):
        return context
    _, _, _, _, _, native, _, _, binding = context
    base = scope.get("api_url") or os.environ.get("VIBE_SUBAGENTS_API_URL", "")
    if not base:
        scope["_phase"] = "dashboard_config"
        base = f"http://127.0.0.1:{dashboard_port()}"
    url = urllib.parse.urlsplit(base)
    # Lifecycle data is private; never follow redirects or send it off-host.
    if (url.scheme != "http" or url.hostname not in ("127.0.0.1", "localhost", "::1")
            or url.username or url.password or url.query or url.fragment
            or url.path not in ("", "/")):
        return {"state": "unconnected", "binding": binding}

    class NoRedirect(urllib.request.HTTPRedirectHandler):
        def redirect_request(self, req, fp, code, msg, headers, newurl):
            return None

    endpoint = base.rstrip("/") + "/api/subagents.json?" + urllib.parse.urlencode(
        {"session_id": native, "internal": "1"})
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}), NoRedirect())
    timeout = float(scope.get("http_timeout_seconds", 2))
    if not 0 < timeout <= 10:
        raise ValueError("invalid subagent HTTP deadline")
    scope["_phase"] = "native_http"
    with opener.open(endpoint, timeout=timeout) as response:
        raw = response.read(1048577)
    if len(raw) > 1048576:
        raise ValueError("subagent response too large")
    data = json.loads(raw)
    scope["_phase"] = "native_contract"
    observation = data.get("observation", {})
    kind = observation.get("kind")
    current_provider = kind == "codex-app-server"
    if (data.get("scope") != {"session_id": native}
            or kind not in ("lifecycle", "codex-app-server")
            or not isinstance(data.get("running"), list)
            or not isinstance(data.get("recent"), list)
            or (current_provider and (observation.get("complete") is not True
                or observation.get("parent_loaded") is not True
                or observation.get("coverage") != "direct_children_of_loaded_parent"))
            or (not current_provider and observation.get("complete") is not False)):
        raise ValueError("scoped lifecycle API unavailable")
    for agent in data["running"] + data["recent"]:
        if agent.get("session_id") != native or agent.get("harness") != "codex":
            raise ScopeError("other parent or harness in scoped response")
        if current_provider and agent.get("native_status", {}).get("type") != agent.get("state"):
            raise ValueError("native agent status mismatch")
    if current_provider and any(agent.get("state") != "active" for agent in data["running"]):
        raise ValueError("non-active agent in native running list")
    recheck_parent(scope, context)
    observed = data["observation"]
    scope["_phase"] = "freshness"
    fresh_at = observed["observed_at"] if current_provider else observed["queried_at"]
    queried = datetime.fromisoformat(fresh_at.replace("Z", "+00:00"))
    if queried.tzinfo is None:
        raise ValueError("query timestamp has no timezone")
    age = time.time() - queried.timestamp()
    last = observed.get("last_event_at")
    event_age = None
    if last:
        event_age = time.time() - datetime.fromisoformat(last.replace("Z", "+00:00")).timestamp()
    if not current_provider and data["running"] and event_age is None:
        raise ValueError("running observation has no lifecycle timestamp")
    return {"state": "observed", "binding": binding, "age": age,
            "event_age": event_age, "data": data}


COMPANY_QUEUE_API_VERSION = "company-queue/v1"
QUEUE_API_VERSION = "queue/v1"

COMMON_STAGE_LABELS = {
    "intake": "접수", "plan": "계획", "test_design": "설계", "implement": "구현",
    "local_verify": "검증", "report": "보고", "deploy": "배포", "requester_confirm": "확인",
}
LEGACY_STAGE_PREFIX = ("intake", "requirements", "plan", "test_design", "implement")
LEGACY_DEPLOY_STAGES = LEGACY_STAGE_PREFIX + (
    "local_verify", "deploy_prepare", "deploy", "request_review", "requester_confirm",
)
LEGACY_STAGE_ORDERS = {
    ("common-workflow", 1): LEGACY_STAGE_PREFIX + ("verify", "report"),
    ("common-workflow", 2): LEGACY_DEPLOY_STAGES,
    ("common-workflow", 3): LEGACY_DEPLOY_STAGES,
    ("deployment-workflow", 1): LEGACY_DEPLOY_STAGES,
    ("deployment-workflow", 2): LEGACY_DEPLOY_STAGES,
    ("deployment-workflow", 3): LEGACY_DEPLOY_STAGES,
    ("deployment-workflow", 4): LEGACY_STAGE_PREFIX + (
        "local_verify", "report", "deploy", "requester_confirm",
    ),
}
LEGACY_STAGE_ALIASES = {
    "requirements": "plan", "verify": "local_verify", "deploy_prepare": "deploy",
    "request_review": "requester_confirm",
}


def queue_stage_display(workflow, current, completed_ids):
    """Present known legacy definitions in the common order without changing API evidence."""
    stage_specs = workflow.get("stages", []) if isinstance(workflow, dict) else []
    stages = [(stage["id"], stage["label"]) for stage in stage_specs if isinstance(stage, dict)
              and isinstance(stage.get("id"), str) and isinstance(stage.get("label"), str)]
    current_id = current.get("id") if isinstance(current, dict) else None
    expected = None
    if (isinstance(workflow, dict) and workflow.get("execution_binding") is False
            and workflow.get("schema_version") in (None, 2)
            and isinstance(workflow.get("definition_id"), str) and type(workflow.get("version")) is int):
        expected = LEGACY_STAGE_ORDERS.get((workflow["definition_id"], workflow["version"]))
    if expected is not None and len(stages) == len(stage_specs) and tuple(key for key, _ in stages) == expected:
        # A merged display stage is complete only when every source stage is explicit.
        sources = {key: set() for key in COMMON_STAGE_LABELS}
        for key in expected:
            sources[LEGACY_STAGE_ALIASES.get(key, key)].add(key)
        completed_ids = {key for key, members in sources.items() if members and members <= completed_ids}
        if isinstance(current_id, str) and current_id in expected:
            current_id = LEGACY_STAGE_ALIASES.get(current_id, current_id)
            current = dict(current, id=current_id, label=COMMON_STAGE_LABELS[current_id],
                           current_position=list(COMMON_STAGE_LABELS).index(current_id) + 1,
                           total_stages=len(COMMON_STAGE_LABELS))
        stages = COMMON_STAGE_LABELS.items()
    flow = [{"id": key, "label": label,
             "state": "current" if key == current_id else "completed" if key in completed_ids else "neutral"}
            for key, label in stages]
    return flow, current


def queue_projection(envelope, *, company_compat=False, top_level_bar=False):
    """Project one server-ordered queue without inferring business metadata."""
    api_version = COMPANY_QUEUE_API_VERSION if company_compat else QUEUE_API_VERSION
    scope = "company" if company_compat else "queue"
    snapshot = envelope.get("result")
    if (envelope.get("ok") is not True or not isinstance(snapshot, dict)
            or snapshot.get("api_version") != api_version
            or snapshot.get("contract_ready", not company_compat) is not True or type(snapshot.get("api_ready")) is not bool
            or snapshot.get("scope") != scope or "ordering" not in snapshot
            or not isinstance(snapshot.get("items"), list)):
        raise ValueError("queue contract version or scope unavailable")
    labels = {"queued": "대기", "in_progress": "진행 중", "confirmation_wait": "확인 대기",
              "condition_wait": "조건 대기", "on_hold": "보류", "done": "완료", "cancelled": "취소"}
    records = []
    seen = set()
    for item in snapshot["items"]:
        if (not isinstance(item, dict) or type(item.get("id")) is not int
                or (company_compat and item.get("scope") != "company") or item["id"] in seen):
            raise ValueError("queue record identity unavailable")
        seen.add(item["id"])
        if ((not company_compat and "classification" not in item)
                or item.get("classification") not in (None, "work", "personal")):
            raise ValueError("queue classification contract unavailable")
        status = item.get("business_status")
        if ((status is None and (company_compat or item.get("business_status_label") is not None))
                or (status is not None and (status not in labels
                    or item.get("business_status_label", labels.get(status)) != labels.get(status)))):
            raise ValueError("company business status contract unavailable")
        if item.get("metadata_present") is not None and type(item["metadata_present"]) is not bool:
            raise ValueError("queue metadata presence contract unavailable")
        if item.get("metadata_present") is False and any(item.get(key) is not None for key in
                ("business_status", "business_workflow", "business_current_stage")):
            raise ValueError("queue metadata presence conflicts with business fields")
        title = item.get("title")
        if ((title is not None and not isinstance(title, str))
                or ((company_compat or item.get("received_at") is not None) and not isinstance(item.get("received_at"), str))
                or any(item.get(key) is not None and type(item[key]) is not bool
                       for key in ("urgent", "important"))):
            raise ValueError("company title, receipt or priority contract unavailable")
        parent = item.get("parent_queue_id")
        if parent is not None and (type(parent) is not int or not isinstance(item.get("parent_title"), str)):
            raise ValueError("company parent contract unavailable")
        progress = item.get("progress")
        # D9: percent is the server value whenever denominator > 0; complete=false only marks an
        # incomplete source child list. Older servers sent complete=false with percent null; keep both.
        if (progress is not None or company_compat) and (not isinstance(progress, dict)
                or any(type(progress.get(key)) is not int or progress[key] < 0
                       for key in ("numerator", "denominator"))
                or type(progress.get("complete")) is not bool
                or (progress["denominator"] == 0 and progress.get("percent") is not None)
                or (progress.get("percent") is not None and
                    (type(progress["percent"]) not in (int, float) or not 0 <= progress["percent"] <= 100))
                or (progress["denominator"] > 0 and progress["complete"] is True and progress.get("percent") is None)):
            raise ValueError("company child progress contract unavailable")
        if company_compat and status in ("done", "cancelled"):
            continue
        record = dict(item)
        record.setdefault("business_workflow", None)
        record.setdefault("business_current_stage", None)
        record["business_status_label"] = labels[status] if status is not None else None
        title_missing = title is None or not title.strip()
        record.update(text="제목 없음" if title_missing else title, title_missing=title_missing,
                      state=record["business_status_label"],
                      queue_status=item.get("execution_status"), stage=item.get("phase"),
                      needs_review=status == "confirmation_wait")
        stage_statuses = item.get("business_stage_statuses", [])
        if not isinstance(stage_statuses, list):
            raise ValueError("company stage statuses contract unavailable")
        completed_ids = {entry["id"] for entry in stage_statuses if isinstance(entry, dict)
                         and isinstance(entry.get("id"), str) and entry.get("status") == "completed"}
        current = record["business_current_stage"]
        if not top_level_bar:
            record["workflow_flow"], current = queue_stage_display(item.get("business_workflow"),
                                                                  current, completed_ids)
            record["business_current_stage"] = current
        if not company_compat:
            record["stage"] = current.get("id") if isinstance(current, dict) else None
        record["importance_label"] = "중요" if item.get("important") is True else "비중요" if item.get("important") is False else ""
        user_input = item.get("latest_user_input")
        try:
            reported = json.loads(user_input.get("text", "")) if isinstance(user_input, dict) else {}
        except (TypeError, ValueError):
            reported = {}
        record["user_report"] = {key: reported[key] for key in (
            "current_description", "next_action", "user_reported_current_progress")
            if isinstance(reported, dict) and isinstance(reported.get(key), str)}
        progress_report = reported.get("user_reported_current_progress") if isinstance(reported, dict) else None
        if isinstance(progress_report, dict) and isinstance(progress_report.get("text"), str):
            record["user_report"]["user_reported_current_progress"] = progress_report["text"]
        records.append(record)
    # Ordering and child progress belong to the API, including unresolved policies.
    return {"state": "observed", "view": "company" if company_compat else "unified", "read_only": True, "binding": None,
            "reason": "단일 큐 조회 전용 · 상태 변경·실행·완료 확인 없음",
            "company_api" if company_compat else "queue_api": {"api_version": api_version, "contract_ready": snapshot.get("contract_ready"),
                            "api_ready": snapshot["api_ready"], "synthetic": snapshot.get("synthetic") is True},
            "ordering": snapshot["ordering"], "total": len(records), "records": records,
            "queued_count": sum(row.get("business_status") == "queued" for row in records),
            "review_count": sum(row["needs_review"] for row in records),
            "observed_at": datetime.now().astimezone().isoformat(), "limited": False}


def company_queue_projection(envelope):
    return queue_projection(envelope, company_compat=True)


def current_task(scope):
    """Project the public queue snapshot without changing any request's owner."""
    context = bound_parent(scope)
    read_only = isinstance(context, dict) and context.get("state") == "parent_unbound"
    if read_only:
        native, binding, cwd = None, None, str(Path.cwd())
    else:
        socket_path, generation, _, parent, harness, native, pid, _, binding = context
        info = rpc("pane.process_info", pane_id=scope["parent_pane"])["process_info"]
        processes = [process for process in info["foreground_processes"] if process.get("pid") == pid]
        cwd = parent.get("cwd")
        if (len(processes) != 1 or processes[0].get("cwd") != cwd
                or not isinstance(cwd, str) or not Path(cwd).is_absolute() or not Path(cwd).is_dir()):
            raise ScopeError("parent pane and Codex cwd do not match")
    def check_scope():
        if read_only:
            if bound_parent(scope) != context:
                raise ScopeError("TUI parent changed during public queue read")
        else:
            recheck_parent(scope, context)

    identity = [] if read_only or harness != "codex" else ["--tool", harness, "--conversation-id", native]
    result = read_queue(scope, cwd, identity, check_scope, check_failure=not read_only)
    if read_only and result.get("state") == "observed":
        result["parent_unbound"] = True
    return result


def bar_queue(timeout):
    """Public snapshot without a conversation or dashboard context."""
    return read_queue({"queue_timeout_seconds": timeout, "defer_task_results": True}, str(Path.home()), [])


def read_queue(scope, cwd, identity_args, check_scope=None, *, check_failure=False):
    for name in ("vibe-agent-workspace", "vibe-request-queue"):
        cli = shutil.which(name) or shutil.which(str(Path.home() / ".local/bin" / name))
        if cli:
            break
    else:
        raise ValueError("public vibe-agent-workspace CLI unavailable")
    timeout = float(scope.get("queue_timeout_seconds", 4))
    if not 0 < timeout <= 10:
        raise ValueError("invalid queue observation deadline")
    deadline = time.monotonic() + timeout

    def read(action, *args):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise TimeoutError("queue observation deadline")
        result = subprocess.run([cli, action, *map(str, args), *identity_args, "--json"], cwd=cwd,
                                capture_output=True, check=True, timeout=remaining)
        if len(result.stdout) > 1048576:
            raise ValueError("queue response too large")
        return json.loads(result.stdout)

    scope["_phase"] = "queue_list"
    try:
        listed = read("queue-list", "--all")
    except (TimeoutError, subprocess.TimeoutExpired, json.JSONDecodeError, subprocess.CalledProcessError) as error:
        stderr_text = error.stderr.decode("utf-8", "replace") if isinstance(getattr(error, "stderr", None), bytes) else (getattr(error, "stderr", None) or "")
        if isinstance(error, subprocess.CalledProcessError) and not re.search(
                r"\bdatabase (?:table )?is (?:locked|busy)\b", stderr_text, re.IGNORECASE):
            raise
        if check_failure:
            check_scope()
        scope["_phase"] = "queue_list"
        return {"state": "transient_failure", "view": "unified", "read_only": True, "binding": None,
                "error_type": type(error).__name__}
    if not isinstance(listed, dict):
        raise ValueError("queue envelope unavailable; legacy fallback disabled")
    if check_scope:
        check_scope()
    # The public CLI prints the HTTP envelope's result after a successful call.
    envelope = {"ok": True, "result": listed} if "api_version" in listed else listed
    result = queue_projection(envelope, top_level_bar=scope.get("defer_task_results") is True)
    result["queue_api"].update(source_cli=cli, operation="queue-list")
    if scope.get("defer_task_results") is not True:
        attach_task_results(result, min(2.0, max(0.0, deadline - time.monotonic())))
    if check_scope:
        check_scope()
    return result


RESULT_OUTCOME_LABELS = {"success": "성공", "failed": "실패", "partial": "부분", "not_run": "미실행", "unknown": "미상"}


def attach_task_results(result, timeout, post=None):
    """Show each task's latest work result (작업 결과) in the detail section; read-only and best effort.

    A missing or older results service leaves the queue view unchanged and only marks the lookup state.
    """
    records = result.get("records") or []
    ids = [row["id"] for row in records if isinstance(row.get("id"), int)]
    if not ids or timeout <= 0:
        result["results_lookup"] = "skipped"
        return result

    def default_post(packet):
        url = os.environ.get("VIBE_REQUEST_RESULTS_API_URL", "http://127.0.0.1:8125/v1/results")
        request = urllib.request.Request(url, json.dumps(packet).encode(), {"Content-Type": "application/json"})
        with urllib.request.urlopen(request, timeout=timeout) as response:
            return json.load(response)

    try:
        body = (post or default_post)({"operation": "by-queue", "queue_ids": ids})
        items = body["result"]["items"] if isinstance(body, dict) and body.get("ok") is True else None
        if not isinstance(items, dict):
            raise ValueError("results lookup unavailable")
    except (OSError, ValueError, KeyError, TypeError):
        result["results_lookup"] = "unavailable"
        return result
    for row in records:
        latest = items.get(str(row.get("id"))) or []
        if latest and isinstance(latest[0], dict):
            item = latest[0]
            label = RESULT_OUTCOME_LABELS.get(item.get("outcome"), "미상")
            row.setdefault("user_report", {})["latest_result"] = f"{label} · {item.get('summary', '')} (판본 {item.get('revision')})"
    result["results_lookup"] = "observed"
    return result


def task_record(item, execution, default_definition=None):
    metadata = item.get("request_data") or {}
    execution = execution if isinstance(execution, dict) else {}
    control = metadata.get("control") or {}
    stage = execution.get("current_stage", "request")
    version, attempt = control.get("version"), control.get("attempt")
    valid_run = isinstance(version, str) and bool(version.strip()) and type(attempt) is int and attempt > 0
    events = control.get("events") or []
    result = next((str(event.get("evidence") or "")[:1024] for event in reversed(events)
        if valid_run and isinstance(event, dict) and event.get("kind") == "result"
        and event.get("version") == version and event.get("attempt") == attempt
        and event.get("stage") == stage and event.get("request_id") == item["id"]
        and event.get("owner_tool") == item.get("owner_tool")
        and event.get("owner_thread") == item.get("owner_conversation_id")), "")
    wait = control.get("wait") or {}
    scope_wait = item.get("control_scope") or {}
    if scope_wait.get("paused") == 1:
        wait = {"kind": "user", "reason": scope_wait.get("evidence"),
                "resume_condition": "실제 사용자 답변 후 원담당 scope-resume 필요"}
    queue_status = item.get("status")
    state = {"queued": "큐 대기", "running": "실행 기록", "done": "기록상 완료",
             "failed": "실패 기록"}.get(queue_status, "진척 미확인")
    if wait:
        state = {"user": "Question 대기", "external": "외부 대기"}.get(wait.get("kind"), "의존 대기")
    elif result:
        state = {"done": "기록상 완료", "failed": "실패 기록", "running": "단계 결과 있음"}.get(item.get("status"), state)
    if item.get("status") == "done" and item.get("completion_review") in ("deferred", "changes_requested"):
        state = "검토 보류" if item["completion_review"] == "deferred" else "수정 요청"
    artifacts = []
    for artifact in execution.get("artifacts", []):
        if not isinstance(artifact, dict):
            continue
        confirmations = [confirmation for confirmation in execution.get("confirmations", [])
            if isinstance(artifact.get("stage"), str) and bool(artifact["stage"])
            and confirmation.get("artifact_id") == artifact.get("id")
            and confirmation.get("artifact_version") == artifact.get("version")
            and confirmation.get("stage") == artifact.get("stage")]
        decision = confirmations[-1] if confirmations else {}
        artifacts.append({"id": artifact.get("id"), "stage": artifact.get("stage"), "version": artifact.get("version"),
                          "reference": artifact.get("reference"), "decision": decision.get("decision", "미확인"),
                          "confirmation_reference": decision.get("reference")})
    updated_age = None
    if item.get("updated_at"):
        updated = datetime.fromisoformat(item["updated_at"].replace("Z", "+00:00"))
        if updated.tzinfo is not None:
            updated_age = time.time() - updated.timestamp()
    definition = metadata.get("definition") or default_definition or {}
    stages = definition.get("stages") or []
    completed = execution.get("completed_stages") or []
    stage_ids = [entry.get("id") for entry in stages if isinstance(entry, dict)]
    valid_definition = (bool(metadata.get("definition")) and bool(stage_ids)
                        and all(isinstance(key, str) and key for key in stage_ids)
                        and len(set(stage_ids)) == len(stages)
                        and execution.get("definition_id") == definition.get("definition_id")
                        and execution.get("definition_version") == definition.get("version")
                        and stage in stage_ids and all(key in stage_ids for key in completed))
    stage_recorded = valid_definition and bool(completed or artifacts)
    verify_complete = valid_definition and "verify" in completed
    verify_review = (stage == "verify" and (control.get("wait") or {}).get("kind") == "user")
    final_review = (queue_status == "done" and bool(item.get("completion_token"))
                    and item.get("completion_review") not in ("deferred", "changes_requested"))
    needs_review = verify_complete and item.get("completion_confirmed") is not True and (verify_review or final_review)
    requester_waiting = (valid_definition and definition.get("definition_id") == "deployment-workflow"
                         and queue_status == "running" and stage == "requester_confirm"
                         and stage not in completed and not wait)
    if requester_waiting:
        state = "요청자 확인 대기"
    active = queue_status == "running" and not wait and not requester_waiting
    priority = (4 if needs_review else 3 if active
                else 2 if queue_status == "queued" and stage_recorded and not wait
                else 1 if wait or requester_waiting or queue_status in ("queued", "done") else 0)
    if valid_definition and not wait:
        if queue_status == "queued" and stage_recorded:
            state = "단계 기록"
        elif active and stage == "verify":
            state = "검증 완료" if verify_complete else "검증 중"
    if needs_review:
        state = "검증완료·확인대기"
    flow = []
    if valid_definition:
        for key in stage_ids:
            status = "waiting"
            if key in completed:
                status = "completed"
                evidence = [artifact for artifact in execution.get("artifacts", [])
                            if artifact.get("stage") == key and artifact.get("id") == "evidence"]
                latest = max(evidence, key=lambda artifact: artifact.get("version", 0), default={})
                if (definition.get("definition_id") == "common-workflow"
                        and str(latest.get("reference", "")).startswith("not-applicable:")):
                    status = "not_applicable"
            elif key == stage:
                status = ("blocked" if wait or requester_waiting else "failed" if item.get("status") == "failed"
                          else "current" if queue_status == "running"
                          else "recorded" if queue_status == "queued" and stage_recorded else "unknown")
            flow.append({"id": key, "state": status})
    elif stage_ids and not execution:
        # Reading old records never fabricates historical stage completion.
        flow = [{"id": key, "state": "waiting" if metadata.get("definition") and item.get("status") == "queued" else "unknown"}
                for key in stage_ids]
    return {"id": item["id"], "text": str(item.get("text") or ""),
            "classification": item.get("classification"), "goal": str(metadata.get("goal") or ""),
            "owner_tool": item.get("owner_tool"), "owner_thread": item.get("owner_conversation_id"),
            "completion_confirmed": item.get("completion_confirmed") is True,
            "review_decision": item.get("completion_review"), "kind": item.get("kind"),
            "stage": execution.get("current_stage"), "state": state, "queue_status": queue_status,
            "waiting": bool(wait) or requester_waiting,
            "needs_review": needs_review, "verify_complete": verify_complete, "priority": priority,
            "completion_token": item.get("completion_token"),
            "wait": str(wait.get("reason") or ""), "result": result,
            "next_action": str((wait.get("resume_condition") or "대기 해소 조건 미기록") if wait
                               else metadata.get("next_action") or "")[:512],
            "version": version, "attempt": attempt, "artifacts": artifacts, "stages": flow,
            "stage_definition": "observed" if valid_definition else "default" if flow else "mismatch" if definition else "undefined",
            "updated_at": item.get("updated_at"), "updated_age": updated_age}


def finish_observation(scope, result, error_type=None, error_module=None):
    """Serialize receipt publication with replacement of the saved TUI scope."""
    guard = None
    try:
        if "scope_inode" in scope:
            path = Path(os.environ["HERDR_SOCKET_PATH"]).with_suffix(
                f".vibe-subagents-{scope['socket_generation']}-{scope['view_pane']}.json")
            guard = os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW))
            fcntl.flock(guard, fcntl.LOCK_SH | fcntl.LOCK_NB)
            metadata = os.fstat(guard.fileno())
            if (metadata.st_uid != os.getuid() or metadata.st_mode & 0o777 != 0o600
                    or metadata.st_size > 16384 or metadata.st_ino != scope["scope_inode"]
                    or not os.path.samestat(metadata, path.lstat())):
                raise ScopeError("saved scope changed")
            saved = json.load(guard)
            if not isinstance(saved, dict) or any(saved.get(key) != scope.get(key) for key in (
                    "view_pid", "view_pane", "view_terminal", "socket_generation", "parent_pane",
                    "parent_terminal", "parent_session", "parent_cli_pids", "parent_stamp", "api_url")):
                raise ScopeError("saved scope changed")
        phase = scope.get("_phase")
        bound_parent(scope)
        scope["_phase"] = phase
        observation_receipt(scope, result, error_type, error_module)
        return result
    except (KeyError, OSError, TypeError, ValueError, subprocess.SubprocessError):
        return {"state": "unconnected", "error_type": "ScopeError", "phase": "herdr_recheck"}
    finally:
        if guard is not None:
            guard.close()


def observation_receipt(scope, result, error_type=None, error_module=None):
    """Keep only stage/type metadata for this exact TUI; no prompts or API payload."""
    try:
        if scope.get("view_pid") != os.getppid() or not re.fullmatch(r"[A-Za-z0-9:_-]+", scope["view_pane"]):
            return
        path = Path(os.environ["HERDR_SOCKET_PATH"]).with_suffix(
            f".vibe-subagents-{scope['socket_generation']}-{scope['view_pane']}.observation.json")
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_NOFOLLOW, 0o600)
        with os.fdopen(fd, "w") as handle:
            json.dump({"state": result["state"], "phase": scope.get("_phase"),
                       "error_type": error_type, "error_module": error_module,
                       "python_executable": sys.executable,
                       "python_version": list(sys.version_info[:2]), "observed_at": time.time()}, handle)
    except (KeyError, OSError, TypeError):
        pass


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--bar-queue":
        try:
            result = bar_queue(sys.argv[2])
        except (KeyError, ValueError, TypeError, OSError, subprocess.SubprocessError):
            result = {"state": "failed", "view": "unified", "read_only": True}
        print(json.dumps(result, ensure_ascii=False))
    elif len(sys.argv) == 3 and sys.argv[1] == "--sidebar":
        try:
            refresh_sidebar(json.loads(sys.argv[2]))
        except (OSError, ValueError, KeyError, TypeError):
            pass
    elif len(sys.argv) == 3 and sys.argv[1] in ("--subagents", "--current-task"):
        scope = {}
        error_type = None
        error_module = None
        try:
            scope = json.loads(sys.argv[2])
            result = current_task(scope) if sys.argv[1] == "--current-task" else subagents(scope)
        except ScopeError as error:
            result = {"state": "unconnected", "reason": str(error)}
            error_type = type(error).__name__
        except (KeyError, ValueError, TypeError, ImportError, OSError, subprocess.SubprocessError) as error:
            result = {"state": "failed"}
            error_type = type(error).__name__
            error_module = getattr(error, "name", None)
        if sys.argv[1] == "--current-task":
            result.setdefault("view", "unified")
            result.setdefault("read_only", True)
        result["phase"] = scope.get("_phase")
        result["error_type"] = error_type or result.get("error_type")
        result = finish_observation(scope, result, result["error_type"], error_module)
        print(json.dumps(result))
    else:
        refresh()
