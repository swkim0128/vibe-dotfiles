# `vibe-dotfiles` 인터페이스 사전 (Reference)

> 시각 아키텍처 지도는 [`docs/architecture-map.html`](architecture-map.html)(원본: [`docs/architecture-map.archify.md`](architecture-map.archify.md)), 설치·배포 절차는 [`docs/deployment.md`](deployment.md), 장애 대응은 [`docs/runbook.md`](runbook.md)를 참조합니다.

---

## 1. `bin/` 주요 유틸리티 명령

| 스크립트 | 용도 | 주요 옵션 · 환경변수 |
| --- | --- | --- |
| `bin/work-board.py` | GitLab MR·파이프라인, Herdr 에이전트 탭, `vibe-agent-workspace` 할 일, `HANDOFF.md`를 한 화면에 표시하는 무-LLM 업무 상태판 | `--watch <초>`(주기 갱신), `--interactive`(curses 할 일 조작). 환경: `WORK_BOARD_HANDOFF`, `WORK_BOARD_HOST`, `WORK_BOARD_WORKSPACE`, `WORK_BOARD_TODO_POLL` |
| `bin/herdr-bar-control.sh` | Herdr 현재 탭의 하단 상태 TUI(`현재 상태 · TUI`) 토글 또는 위치 보장. 소켓 잠금 및 `vibe-herdr view` 실프로세스 검증 수행 | `[toggle\|ensure]`(기본 `toggle`). 문맥: `HERDR_PLUGIN_CONTEXT_JSON`, `HERDR_SOCKET_PATH`, `HERDR_TAB_ID`, `HERDR_PLUGIN_ROOT` |
| `bin/document-review-popup.sh` | PARA 볼트에서 `review_required: true` frontmatter를 가진 Markdown 문서 목록 조회·미리보기·확인 완료 처리 | `--vault <경로>`, `--show-popup [문서]`, `--open <문서>`, `--confirm <문서>`, `--list`, `--list0`. 환경: `PARA_PATH` |
| `bin/term-map-popup.sh` | 설치된 AI 하네스의 공개 명령 `vibe terminal map`을 팝업으로 실행 | 인자 없음 (`vibe` CLI 필요) |
| `bin/dock-badges.sh` | macOS Dock 뱃지(미확인 알림 개수)를 접근성 API(`AXStatusLabel`)로 수집해 `~/.cache/vibe/` 캐시에 원자적 기록 | `--slack`(Slack만 stdout 출력), `--backend tmux\|herdr`, `--read`(캐시 읽기 전용). 환경: `VIBE_DOCK_CONFIG`, `VIBE_CACHE_DIR` |
| `bin/dock-badges-poll.sh` | `dock-badges.sh`를 주기적으로 실행하는 백그라운드 폴러 (PID 파일 관리) | tmux/상태바 폴링용 |
| `bin/ai-usage.sh` | `claude-dashboard` CLI로 Claude(`CC`)·Codex(`CX`)·Gemini(`GM`) 5시간/주간 사용률을 수집해 `~/.cache/vibe/ai-usage`에 기록 | `--print`(stdout 출력, 캐시 미변경). 환경: `VIBE_AI_USAGE_CMD`, `VIBE_CACHE_DIR` |
| `bin/ai-usage-poll.sh` | `ai-usage.sh` 주기 폴러 | 상태바 갱신용 |
| `bin/cli-subagent-hud.sh` | 서브에이전트 HUD 보조 스크립트 | CLI HUD 표시용 |

---

## 2. Herdr CLI · Rust 실행기 · 플러그인 인터페이스

### 2.1 `vibe-herdr` CLI (`~/.config/herdr/vibe-herdr` → `herdr/runtime/target/release/vibe-herdr`)

| 서브커맨드 | 인자 | 동작 |
| --- | --- | --- |
| `config-check` | 없음 | `~/.config/herdr/view.json`과 `bar.json`을 검증하고 JSON 요약(`bar_refresh`, `heading`, `max_rows`, `target_content_rows`) 출력 |
| `status` | `[--sidebar-only]` | 에이전트·큐·상태 요약 출력 |
| `notify` | `[--test done\|blocked]` | `pane.agent_status_changed` 이벤트를 처리하거나 테스트 payload를 Hammerspoon(`herdr-alert.lua`)으로 전달 |
| `focus-alert` | `<대상>` | 완료 알림 클릭 시 해당 Herdr pane으로 포커스 이동 |
| `slack-mentions` | `<aside> <profile> <team> <user> <state>` | Slack 멘션 폴링 |
| `usage` | 없음 | AI CLI 사용량 수집 출력 |
| `status-popup` | `[옵션]` | 68×16 크기의 `현재 상태 · 팝업` UI 렌더링 |
| `view` | 없음 | 하단 상태 TUI 렌더링 (`POPUP_SOCKET` 설정 시 팝업 모드로 분기) |
| `bar` | `ensure --current \| --tab <ID>` | 작업 pane(1~2개)의 프로세스·terminal ID·분할 방향을 보존하면서 하단 전체 폭 상태 TUI를 배치 또는 복원 |

### 2.2 `vibe.top-alert` 플러그인 (`herdr/plugins/top-alert/herdr-plugin.toml`)

최소 Herdr 버전: `0.9.5` · 플랫폼: `macos`

| 구분 | ID / 이벤트 | 실행 명령 | 비고 |
| --- | --- | --- | --- |
| Event | `pane.agent_status_changed` | `../../runtime/target/release/vibe-herdr notify` | 에이전트 완료·입력 대기 시 상단 알림 |
| Action | `vibe.top-alert.bar` | `bash ../../../bin/herdr-bar-control.sh ensure` | 하단 상태 TUI 고정 |
| Action | `vibe.top-alert.toggle-bar` | `bash ../../../bin/herdr-bar-control.sh` | 하단 상태 TUI 열기·닫기 (`prefix+i` / `prefix+ㅑ`) |
| Action | `vibe.top-alert.test` | `../../runtime/target/release/vibe-herdr notify --test blocked` | 상단 중앙 알림 테스트 |
| Pane | `tui` (`placement = "tab"`) | `exec "$HOME/.config/herdr/vibe-herdr" view` | 제목: `현재 상태 · TUI` |
| Pane | `documents` (`placement = "popup"`) | `exec bash "$HOME/.config/herdr/document-review-popup.sh"` | 100% × 90%, 제목: `확인 필요 문서` |
| Pane | `popup` (`placement = "popup"`) | `exec "$HOME/.config/herdr/vibe-herdr" status-popup` | 68 × 16, 제목: `현재 상태 · 팝업` |

### 2.3 `herdr/config.toml` 주요 키바인딩

Prefix 키: `ctrl+b`, `ctrl+space` (`experimental.switch_ascii_input_source_in_prefix = true`)

| 단축키 | 동작 유형 | 대상 |
| --- | --- | --- |
| `prefix+h/j/k/l` (한글 `ㅗ/ㅓ/ㅏ/ㅣ`) | pane 이동 | 인접 pane 포커스 전환 |
| `prefix+v` (`prefix+ㅍ`) / `prefix+z` (`prefix+ㅋ`) | 레이아웃 | 수직 분할 / pane 확대 토글 |
| `prefix+tab` | popup (80% × 80%) | `yazi` 파일 탐색기 |
| `prefix+f` | popup (80% × 60%) | `bash ~/.config/vibe-tools/vibe-terminal.sh fzf --window` |
| `prefix+m` | popup (100% × 90%) | `bash "$HOME/.config/herdr/term-map-popup.sh"` |
| `prefix+d` | popup (100% × 90%) | `bash "$HOME/.config/herdr/document-review-popup.sh"` |
| `prefix+i` / `prefix+ㅑ` | `plugin_action` | `vibe.top-alert.toggle-bar` |

---

## 3. `install.sh` 설치 스텝 목록 (`INSTALL_STEPS`)

선언 정본: `manifests/common.conf` · 구현: `lib/install-steps.sh` (`install_<step>` 함수)

| 순서 | 스텝명 | 수행 내용 |
| --- | --- | --- |
| 1 | `homebrew` | Homebrew 미설치 시 설치 및 arm64 `brew shellenv` 등록 |
| 2 | `brew_packages` | `brew bundle --file Brewfile` 실행 (CLI·에디터·인프라·AI CLI·GUI 앱) |
| 3 | `npm_packages` | `npm-globals.txt`(`nworks`, `intelephense`) 전역 설치 및 `vibe-tools/php-format` `npm ci` |
| 4 | `mise_config` | `~/.config/mise/config.toml` 링크 후 `mise install` 및 `mise reshim` (Python 3.14, Rust 1.99.1) |
| 5 | `uv_tools` | `~/.config/uv/uv.toml` 링크 후 `uv-tools.txt`(`markitdown`, `marker-pdf`) 설치 |
| 6 | `catchtype` | `catchtype/install.sh` 실행 (dmg 서명 검증 후 설치) |
| 7 | `oh_my_zsh` | `~/.oh-my-zsh` 미존재 시 설치 (`RUNZSH=no CHSH=no`) |
| 8 | `zinit` | `~/.local/share/zinit/zinit.git` 미존재 시 클론 |
| 9 | `gui_config` | Ghostty·cmux 설정 링크 및 소켓/훅 안내 출력 |
| 10 | `tmux_tpm` | `~/.tmux/plugins/tpm` 미존재 시 클론 |
| 11 | `tmux_config` | `.tmux.conf` 및 Dock 뱃지 스크립트 링크 |
| 12 | `herdr_config` | `vibe-herdr` Rust 릴리즈 빌드, 링크 생성, 현재 Herdr 세션이면 플러그인 링크·설정 리로드·하단 TUI 배치 |
| 13 | `hammerspoon_config` | `~/.hammerspoon/` 설정·알림 스크립트 링크 |
| 14 | `vibe_tools` | `~/.config/vibe-tools` 링크 및 `vibe-tools/*.sh` 실행 권한 부여 |
| 15 | `nvim_config` | `~/.config/nvim/lua` 링크 |
| 16 | `helix_config` | `~/.config/helix/config.toml` 및 Catppuccin 테마 링크 |
| 17 | `ai_notice` | 외부 AI 하네스(`vibe-ai-config`) 분리 설치 안내 출력 (파일 미수정) |
| 18 | `shell_config` | `~/.zshrc`에 `zsh/aliases.zsh`, `~/.zshenv`·`~/.zprofile`·`~/.zshrc`에 `zsh/env.zsh` source 라인 멱등 등록 |
| 19 | `git_delta` | `core.pager` 미설정 시 `git-delta` 전역 설정 |
| 20 | `git_ignore` | `~/.gitignore_global` 링크 및 `git config --global core.excludesfile` 지정 |
| 21 | `glow_config` | `~/Library/Preferences/glow/` 설정·테마 링크 |
| 22 | `tmux_reload` | 실행 중인 tmux 서버가 있으면 `tmux source-file ~/.tmux.conf` 실행 |

---

## 4. 주요 설정 파일 경로 매핑표

### 4.1 `CONFIG_LINKS` 심볼릭 링크 (`manifests/common.conf`)

| 단계 그룹 | 호스트 대상 경로 (`$HOME/...`) | 저장소 원본 경로 |
| --- | --- | --- |
| `gui_config` | `~/.config/ghostty/config` | `ghostty/config` |
| `gui_config` | `~/.config/cmux/cmux.json` | `cmux/cmux.json` |
| `tmux_config` | `~/.tmux.conf` | `tmux/.tmux.conf` |
| `tmux_config` / `herdr_config` | `~/.config/bin/dock-badges.sh` | `bin/dock-badges.sh` |
| `tmux_config` | `~/.config/bin/dock-badges-poll.sh` | `bin/dock-badges-poll.sh` |
| `herdr_config` | `~/.config/herdr/config.toml` | `herdr/config.toml` |
| `herdr_config` | `~/.config/herdr/vibe-herdr` | `herdr/runtime/target/release/vibe-herdr` |
| `herdr_config` | `~/.config/herdr/bar.json` | `herdr/runtime/bar.json` |
| `herdr_config` | `~/.config/herdr/view.json` | `herdr/runtime/view.json` |
| `herdr_config` | `~/.config/herdr/bar-control.sh` | `bin/herdr-bar-control.sh` |
| `herdr_config` | `~/.config/herdr/term-map-popup.sh` | `bin/term-map-popup.sh` |
| `herdr_config` | `~/.config/herdr/document-review-popup.sh` | `bin/document-review-popup.sh` |
| `herdr_config` | `~/.config/herdr/status.py`, `hud.py` | `herdr/status.py`, `herdr/hud.py` |
| `herdr_config` | `~/.config/yazi/keymap.toml` | `yazi/keymap.toml` |
| `hammerspoon_config` | `~/.hammerspoon/init.lua`, `herdr-alert.lua`, `herdr-alert.json` | `hammerspoon/*` |
| `vibe_tools` | `~/.config/vibe-tools` | `vibe-tools` |
| `nvim_config` | `~/.config/nvim/lua` | `nvim/lua` |
| `helix_config` | `~/.config/helix/config.toml`, `themes/catppuccin_mocha_terminal.toml` | `helix/*` |
| `mise_config` | `~/.config/mise/config.toml` | `mise/config.toml` |
| `uv_tools` | `~/.config/uv/uv.toml` | `uv/uv.toml` |
| `git_ignore` | `~/.gitignore_global` | `git/gitignore_global` |
| `glow_config` | `~/Library/Preferences/glow/glow.yml`, `catppuccin-macchiato.json` | `glow/*` |

### 4.2 셸 등록 및 외부 하네스 경계

| 호스트 파일 | 연결 방식 | 내용 |
| --- | --- | --- |
| `~/.zshenv`, `~/.zprofile`, `~/.zshrc` | `source` 라인 추가 | `zsh/env.zsh` (`OPENSPEC_TELEMETRY=0`, `DO_NOT_TRACK=1`, `mise activate zsh --shims`, `UV_PYTHON`) |
| `~/.zshrc` | `source` 라인 추가 | `zsh/aliases.zsh` (`vim`/`vi`/`lg`, `gco`/`gbd`, `tools`, `codex` 래퍼, `cmux-*` 런처, Herdr `작업 · `/`exec · ` 패널 제목 고정) |
| `~/.config/vibe-dotfiles/profile` | 파일 기록 | 머신 프로필 식별값 (`work` 또는 `personal`) |
| `~/.local/bin/vibe-terminal` | 외부 설치기(`vibe-ai-config`) | `vibe-ai-config`의 `scripts/terminal-suite/vibe-terminal.sh` 링크 (본 저장소 비소유) |
