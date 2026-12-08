# ~/.config/vibe-dotfiles/zsh/aliases.zsh
# ~/.zshrc 에서 다음 줄로 불러오세요:
#   source ~/Project/vibe-dotfiles/zsh/aliases.zsh

# ── 에디터 ────────────────────────────────────────────
alias vim="nvim"
alias vi="nvim"
export EDITOR="nvim"

# ── PARA 환경변수 (vibe-ai-config CLAUDE-delegation.md SSoT) ─────────
# 회사컴/개인컴 양쪽에서 git pull 로 자동 동기화. 머신별 차이는 PERSONAL_PARA_ROOT 만.
export KB_ROOT="${KB_ROOT:-$HOME/Project/vibe-dotfiles/docs/knowledge-base}"
export PARA_PROJECTS_ROOT="${PARA_PROJECTS_ROOT:-$HOME/Project/para/01.Projects}"
# PERSONAL_PARA_ROOT — 개인용 LLM 지식 위키 (머신별 자율 export, 기본값 없음)
#   개인컴 예시: export PERSONAL_PARA_ROOT="$HOME/Project/personal-para"
#   회사컴: 미설정 유지 — 이중 볼트 가드레일 자동 활성화

# ── Git TUI ───────────────────────────────────────────
alias lg="lazygit"

# ── Git 브랜치 fzf ────────────────────────────────────
unalias gco 2>/dev/null
function gco() {
  local branch
  branch=$(git for-each-ref --sort=-committerdate \
    --format='%(refname:lstrip=2)%09%(HEAD)%09%(worktreepath)' refs/heads/ \
    | awk -F '\t' '$2 == "*" || $3 == "" { print $1 }' \
    | fzf --height=50% --reverse --border \
          --prompt="브랜치 전환: " \
          --preview='git log --oneline --color=always -10 {} 2>/dev/null')
  [[ -n "$branch" ]] && git checkout --no-guess "$branch"
}

unalias gbd 2>/dev/null
function gbd() {
  local branches
  branches=$(git branch | sed 's/^[* ]*//' \
    | fzf --multi --height=50% --reverse --border \
          --prompt="삭제할 브랜치 (Tab: 다중선택): " \
          --preview='git log --oneline --color=always -10 {}')
  [[ -n "$branches" ]] && git branch -d ${(f)branches}
}

# ── Vibe Coding ───────────────────────────────────────
# vibe/vhelp/claude-{delegate,callback,switch} alias 와 Ctrl+F 위젯은
# AI 하네스의 별도 설치기가 등록한다.
# (해당 install.sh 가 ~/.zshrc 에 source 라인을 멱등 추가)

# 터미널에서는 런처가 Herdr 역할을 판정하고 사용자가 입력한 인자를 함께 전달한다.
unalias codex 2>/dev/null
function codex() {
  if [[ -t 0 && -t 1 ]] && (( $+commands[vibe] )); then
    command vibe terminal launch codex "$@"
    return $?
  fi
  command codex "$@"
}

# ── cmux per-project 워크스페이스 런처 ────────────────
cmux-proj() { bash "$HOME/.config/vibe-tools/cmux-proj.sh" "$@"; }
# cmux 듀얼-프로젝트 워크스페이스 런처
cmux-dual() { bash "$HOME/.config/vibe-tools/cmux-proj-dual.sh" "$@"; }
# cmux 수동처리 스크립트 작업 런처 (서버 실행용)
cmux-ops() { bash "$HOME/.config/vibe-tools/cmux-proj-ops.sh" "$@"; }
# cmux diff 리뷰 래퍼 (ws/surface 자동 해석)
cmux-review() { bash "$HOME/.config/vibe-tools/cmux-proj-review.sh" "$@"; }
# cmux 워크스페이스 닫기 (tmux 세션 유지 — cmux-proj 로 설정 그대로 재오픈)
cmux-close() { bash "$HOME/.config/vibe-tools/cmux-proj-close.sh" "$@"; }
# cmux 앱+k8s매니페스트 페어 워크스페이스 런처 (cmux 탭 2개)
cmux-pair() { bash "$HOME/.config/vibe-tools/cmux-proj-pair.sh" "$@"; }

# ── fzf 기반 도구 런처 ────────────────────────────────
function tools() {
  local cmds=(
    "btop:🖥️  시스템 모니터링"
    "lazygit:📦 Git UI"
    "duf:💾 디스크 사용량"
    "dust:📁 폴더 크기 분석"
    "fastfetch:ℹ️  시스템 정보"
  )
  local selected=$(printf '%s\n' "${cmds[@]}" | fzf --delimiter=: --with-nth=2 \
    --height=40% --reverse --border --prompt="도구 선택: ")
  local cmd="${selected%%:*}"
  [[ -n "$cmd" ]] && eval "$cmd"
}

# ── Herdr 작업·exec 패널의 셸 제목 고정 ─────────────────
# Herdr 패널 label이 `작업 · `·`exec · `으로 시작하는 대화형 셸에서만 자동 제목을 끄고
# 제목을 label로 고정한다(셸을 다시 시작해도 유지). Herdr 밖·label 없는 셸·조회 실패는
# 기존 동작 그대로다. label 조회는 셸 시작 때 1회, 1초 제한이다.
if [[ -o interactive && -n "${HERDR_PANE_ID:-}" ]] && (( $+commands[herdr] && $+commands[jq] && $+commands[perl] )); then
  () {
    local label
    label=$(perl -e 'alarm 1; exec @ARGV' herdr pane get "$HERDR_PANE_ID" 2>/dev/null \
      | jq -r '.result.pane.label // empty' 2>/dev/null)
    [[ "$label" == "작업 · "?* || "$label" == "exec · "?* ]] || return 0
    typeset -g DISABLE_AUTO_TITLE=true VIBE_HERDR_PANE_TITLE="$label"
    function _vibe_herdr_pane_title() { print -rn -- $'\e]0;'"$VIBE_HERDR_PANE_TITLE"$'\a'; }
    autoload -Uz add-zsh-hook
    add-zsh-hook precmd _vibe_herdr_pane_title
    _vibe_herdr_pane_title
  }
fi
