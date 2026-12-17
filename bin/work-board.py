#!/usr/bin/env python3
"""work-board — 무-LLM 업무 상태판.

내가 만든 GitLab MR(열림·오늘 머지)과 파이프라인, Herdr 에이전트 탭 상태,
현재 작업과 해야 할 일(vibe-agent-workspace work-board), HANDOFF 보드 절을 한 화면에
보여 준다. 상태가 바뀌면 Herdr 알림을 띄운다.

사용:
  work-board.py                      # 한 번 출력
  work-board.py --watch 120          # 120초마다 전체 새로고침, 할 일은 짧은 주기로 변경분만 확인
  work-board.py --interactive        # 패널에서 할 일 선택·완료·메모·추가(curses)
환경:
  WORK_BOARD_HANDOFF    보드 절을 읽을 파일 (기본 ~/Project/para/HANDOFF.md)
  WORK_BOARD_HOST       GitLab 호스트 (기본 labs.cowave.kr)
  WORK_BOARD_WORKSPACE  작업·할 일 CLI (기본 PATH 의 vibe-agent-workspace)
  WORK_BOARD_TODO_POLL  할 일 변경 확인 주기 초 (기본 5)
"""
import argparse
import datetime as dt
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

HOST = os.environ.get("WORK_BOARD_HOST", "labs.cowave.kr")
HANDOFF = Path(os.environ.get("WORK_BOARD_HANDOFF", Path.home() / "Project/para/HANDOFF.md"))
STATE = Path.home() / ".cache/work-board/state.json"
WORKSPACE = os.environ.get("WORK_BOARD_WORKSPACE") or shutil.which("vibe-agent-workspace") or "vibe-agent-workspace"
TODO_POLL = int(os.environ.get("WORK_BOARD_TODO_POLL", "5"))
CALLER = ["--tool", "manual", "--conversation-id", "work-board"]
TODO_MARK = {"open": "☐", "doing": "◐", "done": "☑", "skipped": "⊘"}
KST = dt.timezone(dt.timedelta(hours=9))
ICON = {"success": "✅", "failed": "❌", "running": "⏳", "pending": "⏳", "created": "⏳",
        "canceled": "⛔", "skipped": "·", "manual": "✋", None: "·"}


def gl(path):
    r = subprocess.run(["glab", "api", "--hostname", HOST, path],
                       capture_output=True, text=True, timeout=30)
    if r.returncode != 0:
        raise RuntimeError(r.stderr.strip() or r.stdout.strip())
    return json.loads(r.stdout)


def short(s, n):
    return s if len(s) <= n else s[: n - 1] + "…"


def proj_name(mr):
    return mr["references"]["full"].split("!")[0].rsplit("/", 1)[-1]


def collect_mrs(state):
    rows, today = [], dt.datetime.now(KST).replace(hour=0, minute=0, second=0, microsecond=0)
    opened = gl("merge_requests?scope=created_by_me&state=opened&per_page=50")
    merged = gl("merge_requests?scope=created_by_me&state=merged&per_page=8&order_by=updated_at&updated_after="
                + urllib.parse.quote(today.isoformat()))
    for mr in opened:
        pid, iid = mr["project_id"], mr["iid"]
        d = gl(f"projects/{pid}/merge_requests/{iid}")
        ap = gl(f"projects/{pid}/merge_requests/{iid}/approvals")
        pipe = (d.get("head_pipeline") or {}).get("status")
        appr = "승인" if ap.get("approved_by") else "미승인"
        key = f"mr:{pid}!{iid}"
        state[key] = f"opened/{appr}/{pipe}"
        rows.append(f"{ICON.get(pipe, '?')} {proj_name(mr)} !{iid} → {mr['target_branch']} · {appr} · "
                    f"{short(mr['title'], 50)}")
    seen = set()
    for mr in merged:
        pid, tgt = mr["project_id"], mr["target_branch"]
        state[f"mr:{pid}!{mr['iid']}"] = "merged"
        rows.append(f"🔀 {proj_name(mr)} !{mr['iid']} 머지됨 → {tgt} · {short(mr['title'], 50)}")
        if (pid, tgt) in seen:
            continue
        seen.add((pid, tgt))
        p = gl(f"projects/{pid}/pipelines?ref={urllib.parse.quote(tgt)}&per_page=1")
        if p:
            st = p[0]["status"]
            state[f"pipe:{pid}:{tgt}"] = f"{p[0]['id']}/{st}"
            rows.append(f"   └ {tgt} 파이프라인 {p[0]['id']} {ICON.get(st, '?')} {st}")
    return rows


def collect_agents(state):
    r = subprocess.run(["herdr", "agent", "list"], capture_output=True, text=True, timeout=15)
    if r.returncode != 0:
        return [f"(herdr 조회 실패: {short(r.stderr.strip(), 60)})"]
    rows = []
    for a in json.loads(r.stdout)["result"]["agents"]:
        if a.get("focused"):
            continue
        st = a.get("agent_status", "?")
        state[f"agent:{a['pane_id']}"] = st
        mark = {"working": "⏳", "idle": "·", "blocked": "✋"}.get(st, "?")
        title = a.get("terminal_title_stripped", "").split(" | ")[-1]
        rows.append(f"{mark} {st:7} {a['agent']:6} {short(title, 60)}")
    return rows


def workspace(*args, timeout=15):
    """Call the vibe-agent-workspace CLI; returns its result or raises with the CLI's own error."""
    r = subprocess.run([WORKSPACE, *args], capture_output=True, text=True, timeout=timeout)
    try:
        value = json.loads(r.stdout if r.returncode == 0 else r.stderr)
    except ValueError:
        raise RuntimeError(short((r.stderr or r.stdout).strip() or f"exit {r.returncode}", 80)) from None
    if not value.get("ok"):
        raise RuntimeError(short(str(value.get("error")), 80))
    return value["result"]


def fetch_board(since=None):
    args = ["board"] + (["--since-json", json.dumps(since)] if since else [])
    return workspace(*args)


def todo_rows(board, state):
    """[현재 작업 · 해야 할 일] 줄과 선택 가능한 할 일 목록."""
    rows, selectable = [], []
    for task in board.get("tasks", []):
        prog = task["primary_progress"]["label"]
        flags = "".join(f" [{f}]" for f in task["flags"])
        result = task.get("latest_result") or {}
        rows.append(f"#{task['id']} {short(task['title'] or '', 44)} · {task['status_label']} · "
                    f"{task['stage'] or '단계 미기록'} · {prog}{flags}")
        if task["todo_progress"]["complete"]:
            state[f"checklist:{task['id']}"] = "complete"
        for todo in task["todos"]:
            state[f"todo:{task['id']}.{todo['id']}"] = todo["status"]
            memo = f" — {short(todo['memo'], 40)}" if todo.get("memo") else ""
            selectable.append((len(rows), task["id"], todo))
            rows.append(f"   {TODO_MARK.get(todo['status'], '?')} {todo['id']:>3} {short(todo['title'], 50)}{memo}")
        if result.get("summary"):
            rows.append(f"   └ 결과: {short(result['summary'], 60)}")
    for h in board.get("health", []):
        if h["status"] == "fail":
            rows.append(f"(! {h['name']}: {h['detail']} — {h.get('hint', '')})")
    return rows or ["(진행 중 작업 없음)"], selectable


def board_section():
    try:
        text = HANDOFF.read_text(encoding="utf-8")
    except OSError as e:
        return [f"(HANDOFF 읽기 실패: {e})"]
    s, e = text.find("<!-- board:start -->"), text.find("<!-- board:end -->")
    if s < 0 or e < 0:
        return ["(HANDOFF 에 board 절 없음)"]
    return [l for l in text[s + len("<!-- board:start -->"):e].strip().splitlines()]


def notify(prev, cur):
    changes = []
    for k, v in cur.items():
        old = prev.get(k)
        if old is None or old == v:
            continue
        if k.startswith("agent:") and not (old == "working" and v in ("idle", "blocked")):
            continue  # 에이전트는 작업 종료·질문만 알림
        changes.append(f"{k} {old} → {v}")
    for k, v in cur.items():
        if k.startswith("checklist:") and prev.get(k) is None:
            changes.append(f"{k} 체크리스트 완료 — 단계 확인 필요")
    if changes:
        subprocess.run(["herdr", "notification", "show", "work-board 변경",
                        "--body", "\n".join(changes[:5]), "--sound", "done"],
                       capture_output=True, timeout=10)
    return changes


def load_state():
    try:
        return json.loads(STATE.read_text()) if STATE.exists() else {}
    except ValueError:
        return {}


def render(cache=None, board=None):
    """cache: 직전 MR·작업 탭 줄을 재사용(할 일만 바뀐 짧은 주기 새로고침). board: 이미 받은 보드."""
    prev = load_state()
    cur, out = {}, []
    now = dt.datetime.now(KST).strftime("%m-%d %H:%M:%S")
    out.append(f"━━ work-board {now} ━━")
    if cache is None:
        cache = {"mrs": [], "agents": [], "keys": {}}
        try:
            cache["mrs"] = collect_mrs(cache["keys"]) or ["(열린 MR 없음)"]
        except Exception as e:  # noqa: BLE001 — 상태판은 일부 실패해도 계속 보여 준다
            cache["mrs"] = [f"(GitLab 조회 실패: {short(str(e), 80)})"]
        cache["agents"] = collect_agents(cache["keys"])
    cur.update(cache["keys"])
    out.append("\n[MR · 파이프라인]")
    out += cache["mrs"]
    out.append("\n[작업 탭]")
    out += cache["agents"]
    out.append("\n[현재 작업 · 해야 할 일]")
    try:
        board = board or fetch_board()
        rows, _ = todo_rows(board, cur)
        out += rows
        cur["board_cursor"] = board["cursor"]
    except Exception as e:  # noqa: BLE001 — 서버 없음·옛 판본이면 이 절만 빠진다
        out.append(f"(작업 보드 조회 실패: {short(str(e), 80)})")
    out.append("\n[보드 · HANDOFF]")
    out += board_section()
    changes = notify(prev, {k: v for k, v in cur.items() if k != "board_cursor"})
    if changes:
        out.append("\n[직전 대비 변경]")
        out += [f"• {c}" for c in changes]
    STATE.parent.mkdir(parents=True, exist_ok=True)
    # 할 일 키는 이번 보드 기준으로 교체해 사라진 항목이 남지 않게 한다.
    kept = {k: v for k, v in prev.items() if not k.startswith(("todo:", "checklist:"))}
    STATE.write_text(json.dumps({**kept, **cur}, ensure_ascii=False))
    return "\n".join(out), cache


def board_changed():
    """since 커서로 변경 여부만 확인(p-layer poll_cursor 패턴). 바뀐 보드 또는 None."""
    since = load_state().get("board_cursor")
    try:
        board = fetch_board(since)
    except Exception:  # noqa: BLE001
        return None
    return board if board.get("changed", True) else None


def watch(period):
    text, cache = render()
    last_full = time.monotonic()
    while True:
        sys.stdout.write("\033[2J\033[H" + text + "\n")
        sys.stdout.flush()
        time.sleep(min(TODO_POLL, period))
        if time.monotonic() - last_full >= period:
            text, cache = render()
            last_full = time.monotonic()
            continue
        board = board_changed()
        if board is not None:
            text, cache = render(cache, board)


def interactive(stdscr):
    """패널 입력 모드: ↑↓/jk 선택 · x 완료/재개 · d 진행 중 · s 건너뜀 · m 메모 · a 추가 · r 새로고침 · q 종료."""
    import curses
    curses.curs_set(0)
    stdscr.timeout(TODO_POLL * 1000)
    selected, message, board = 0, "", None

    def prompt(label):
        h, w = stdscr.getmaxyx()
        curses.echo()
        curses.curs_set(1)
        stdscr.move(h - 1, 0)
        stdscr.clrtoeol()
        stdscr.addstr(h - 1, 0, label[: w - 1])
        stdscr.refresh()
        try:
            value = stdscr.getstr(h - 1, min(len(label) + 1, w - 2), 400).decode("utf-8", "replace").strip()
        finally:
            curses.noecho()
            curses.curs_set(0)
        return value

    while True:
        try:
            board = fetch_board()
            rows, items = todo_rows(board, {})
        except Exception as e:  # noqa: BLE001
            rows, items = [f"(작업 보드 조회 실패: {short(str(e), 80)})"], []
        selected = max(0, min(selected, len(items) - 1))
        stdscr.erase()
        h, w = stdscr.getmaxyx()
        stdscr.addstr(0, 0, "━━ 해야 할 일 · x 완료 d 진행 s 건너뜀 m 메모 a 추가 r 새로고침 q 종료"[: w - 1])
        marked = items[selected][0] if items else -1
        for i, line in enumerate(rows[: h - 3]):
            attr = curses.A_REVERSE if i == marked else curses.A_NORMAL
            stdscr.addstr(i + 1, 0, line[: w - 1], attr)
        stdscr.addstr(h - 2, 0, message[: w - 1])
        stdscr.refresh()
        key = stdscr.getch()
        if key == -1:
            continue  # 주기 새로고침
        message = ""
        if key in (ord("q"), 27):
            return
        if key in (curses.KEY_DOWN, ord("j")):
            selected += 1
            continue
        if key in (curses.KEY_UP, ord("k")):
            selected -= 1
            continue
        if key == ord("r") or not items and key != ord("a"):
            continue
        try:
            if key == ord("a"):
                tasks = [t["id"] for t in (board or {}).get("tasks", [])]
                task = items[selected][1] if items else (tasks[0] if tasks else None)
                if task is None:
                    message = "추가할 작업이 없습니다(진행 중 작업 없음)"
                    continue
                title = prompt(f"#{task} 에 추가할 할 일:")
                if title:
                    workspace("todo", "add", str(task), title, "--origin", "user", *CALLER)
                    message = "추가했습니다"
                continue
            _, _, todo = items[selected]
            if key == ord("x"):
                workspace("todo", "reopen" if todo["status"] in ("done", "skipped") else "done", str(todo["id"]), *CALLER)
            elif key == ord("d"):
                workspace("todo", "start", str(todo["id"]), *CALLER)
            elif key == ord("s"):
                workspace("todo", "skip", str(todo["id"]), *CALLER)
            elif key == ord("m"):
                text = prompt(f"{todo['id']} 메모(빈 값은 취소):")
                if text:
                    workspace("todo", "memo", str(todo["id"]), text, *CALLER)
            message = "반영했습니다"
        except Exception as e:  # noqa: BLE001 — CAS 충돌 등은 보여 주고 다시 읽는다
            message = f"반영 실패: {short(str(e), 70)} — 다시 읽었습니다"


def main():
    ap = argparse.ArgumentParser(description="무-LLM 업무 상태판")
    ap.add_argument("--watch", type=int, metavar="초", help="주기 새로고침")
    ap.add_argument("--interactive", action="store_true", help="할 일 입력 모드(curses)")
    a = ap.parse_args()
    if a.interactive:
        import curses
        curses.wrapper(interactive)
        return
    if not a.watch:
        print(render()[0])
        return
    watch(a.watch)


if __name__ == "__main__":
    main()
