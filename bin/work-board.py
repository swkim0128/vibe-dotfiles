#!/usr/bin/env python3
"""work-board — 무-LLM 업무 상태판.

내가 만든 GitLab MR(열림·오늘 머지)과 파이프라인, Herdr 에이전트 탭 상태,
HANDOFF 보드 절을 한 화면에 보여 준다. 상태가 바뀌면 Herdr 알림을 띄운다.

사용:
  work-board.py                 # 한 번 출력
  work-board.py --watch 120     # 120초마다 새로고침(패널 상주)
환경:
  WORK_BOARD_HANDOFF  보드 절을 읽을 파일 (기본 ~/Project/para/HANDOFF.md)
  WORK_BOARD_HOST     GitLab 호스트 (기본 labs.cowave.kr)
"""
import argparse
import datetime as dt
import json
import os
import subprocess
import sys
import time
import urllib.parse
from pathlib import Path

HOST = os.environ.get("WORK_BOARD_HOST", "labs.cowave.kr")
HANDOFF = Path(os.environ.get("WORK_BOARD_HANDOFF", Path.home() / "Project/para/HANDOFF.md"))
STATE = Path.home() / ".cache/work-board/state.json"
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
    if changes:
        subprocess.run(["herdr", "notification", "show", "work-board 변경",
                        "--body", "\n".join(changes[:5]), "--sound", "done"],
                       capture_output=True, timeout=10)
    return changes


def render():
    prev = json.loads(STATE.read_text()) if STATE.exists() else {}
    cur, out = {}, []
    now = dt.datetime.now(KST).strftime("%m-%d %H:%M:%S")
    out.append(f"━━ work-board {now} ━━")
    out.append("\n[MR · 파이프라인]")
    try:
        out += collect_mrs(cur) or ["(열린 MR 없음)"]
    except Exception as e:  # noqa: BLE001 — 상태판은 일부 실패해도 계속 보여 준다
        out.append(f"(GitLab 조회 실패: {short(str(e), 80)})")
    out.append("\n[작업 탭]")
    out += collect_agents(cur)
    out.append("\n[보드 · HANDOFF]")
    out += board_section()
    changes = notify(prev, cur)
    if changes:
        out.append("\n[직전 대비 변경]")
        out += [f"• {c}" for c in changes]
    STATE.parent.mkdir(parents=True, exist_ok=True)
    STATE.write_text(json.dumps({**prev, **cur}, ensure_ascii=False))
    return "\n".join(out)


def main():
    ap = argparse.ArgumentParser(description="무-LLM 업무 상태판")
    ap.add_argument("--watch", type=int, metavar="초", help="주기 새로고침")
    a = ap.parse_args()
    if not a.watch:
        print(render())
        return
    while True:
        text = render()
        sys.stdout.write("\033[2J\033[H" + text + "\n")
        sys.stdout.flush()
        time.sleep(a.watch)


if __name__ == "__main__":
    main()
