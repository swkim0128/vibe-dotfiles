#!/bin/bash
set -euo pipefail

fail() {
  printf '%s\n%s\n' "$1" 'Codex 패널에서 다시 실행: prefix+i (한글: prefix+ㅑ)' >&2
  exit 2
}

mode=${1:-toggle}
[[ $# -le 1 && ( "$mode" == toggle || "$mode" == ensure ) ]] || fail '지원하지 않는 상태 TUI 동작입니다.'
context=${HERDR_PLUGIN_CONTEXT_JSON:-'{}'}
caller=$(jq -er '.pane_id // .focused_pane_id // empty' <<<"$context") || fail '호출 패널 문맥이 없습니다.'
tab=$(jq -er '.tab_id // empty' <<<"$context") || fail '호출 탭 문맥이 없습니다.'
[[ "$tab" =~ ^[[:alnum:]_:-]+$ ]] || fail '호출 탭을 확인할 수 없습니다.'
[[ ${HERDR_PANE_ID:-$caller} == "$caller" && ${HERDR_TAB_ID:-$tab} == "$tab" ]] ||
  fail '호출 패널과 탭의 문맥이 서로 다릅니다.'
[[ -n "${HERDR_SOCKET_PATH:-}" && -n "${HERDR_PLUGIN_ROOT:-}" ]] || fail 'Herdr 플러그인 실행 문맥이 없습니다.'
test -S "$HERDR_SOCKET_PATH" || fail 'Herdr 플러그인 소켓을 확인하지 못했습니다.'

lock="$HERDR_SOCKET_PATH.vibe-bar-toggle.$tab"
mkdir "$lock" 2>/dev/null || fail '같은 탭의 상태 TUI를 이미 확인하고 있습니다.'
trap 'rmdir "$lock"' EXIT
parent=$(herdr pane get "$caller")
workspace=$(jq -er '.result.pane.workspace_id' <<<"$parent") || fail '호출 작업공간을 확인하지 못했습니다.'
[[ ${HERDR_WORKSPACE_ID:-$workspace} == "$workspace" ]] || fail '호출 작업공간 문맥이 서로 다릅니다.'
jq -e --arg pane "$caller" --arg tab "$tab" \
  '.result.pane | .pane_id == $pane and .tab_id == $tab' \
  <<<"$parent" >/dev/null || fail '현재 호출 패널의 위치가 바뀌었습니다.'

runner="$HOME/.config/herdr/vibe-herdr"
binary=$(realpath "$runner")
release=$(realpath "$HERDR_PLUGIN_ROOT/../../runtime/target/release/vibe-herdr")
[[ -x "$binary" && -x "$release" ]] || fail '등록된 상태 실행기를 확인할 수 없습니다.'

view_pid() {
  local info candidate executable pid
  info=$(herdr pane process-info --pane "$1") || return
  candidate=$(jq -r '.result.process_info.foreground_processes[]
    | select(.name == "vibe-herdr" and .argv[1] == "view")
    | [.argv[0], .pid] | @tsv' <<<"$info") || return
  while IFS=$'\t' read -r executable pid; do
    [[ -n "$executable" ]] || continue
    [[ "$executable" = /* && "$pid" =~ ^[0-9]+$ ]] || return 2
    executable=$(realpath "$executable") || return
    [[ "$executable" == "$binary" || "$executable" == "$release" ]] || return 2
    printf '%s\n' "$pid"
  done <<<"$candidate"
}

bottom_layout() {
  jq -e --arg pane "$1" --arg tab "$tab" '
    .result.layout | select(.tab_id == $tab and .zoomed == false and (.panes | length) > 1)
    | select(any(.splits[]; .id == "split_0_root" and .direction == "down"))
    | select(.area as $area | any(.panes[]; .pane_id == $pane and
        .rect.x == $area.x and .rect.width == $area.width and
        .rect.y > $area.y and (.rect.y + .rect.height) == ($area.y + $area.height)))
  '
}

panes=$(herdr pane list --workspace "$workspace")
members=$(jq -r --arg tab "$tab" '.result.panes[] | select(.tab_id == $tab) | [.pane_id, .terminal_id] | @tsv' <<<"$panes")
bar='' terminal='' pid=''
while IFS=$'\t' read -r pane identity; do
  [[ -n "$pane" ]] || continue
  match=$(view_pid "$pane") || fail '상태 TUI의 실제 프로세스를 확인하지 못했습니다.'
  [[ -n "$match" ]] || continue
  [[ -z "$bar" && "$match" =~ ^[0-9]+$ && -n "$identity" ]] || fail '같은 탭의 상태 TUI를 유일하게 확인하지 못했습니다.'
  bar=$pane terminal=$identity pid=$match
done <<<"$members"

if [[ -n "$bar" ]]; then
  herdr pane layout --pane "$bar" | bottom_layout "$bar" >/dev/null ||
    fail '현재 탭의 전체 폭 하단 상태 TUI를 확인하지 못했습니다.'
  live=$(herdr pane get "$bar")
  jq -e --arg pane "$bar" --arg terminal "$terminal" --arg tab "$tab" --arg workspace "$workspace" '
    .result.pane | .pane_id == $pane and .terminal_id == $terminal and .tab_id == $tab
      and .workspace_id == $workspace and .agent == null
  ' <<<"$live" >/dev/null || fail '상태 TUI의 대상이 바뀌었습니다.'
  [[ "$(view_pid "$bar")" == "$pid" ]] || fail '상태 TUI의 전경 프로세스가 바뀌었습니다.'
fi

if [[ -z "$bar" || "$mode" == ensure ]]; then
  agent=$(jq -r '.result.pane.agent // empty' <<<"$parent")
  if [[ "$agent" == "codex" ]]; then
    "$runner" bar ensure --tab "$tab" --parent-pane "$caller"
  elif [[ "$agent" == "agy" || "$agent" == "claude" ]]; then
    "$runner" bar ensure --tab "$tab"
  else
    fail '상태 TUI를 연결할 AI 패널(codex/agy/claude)이 아닙니다.'
  fi
else
  herdr plugin pane close "$bar"
fi
