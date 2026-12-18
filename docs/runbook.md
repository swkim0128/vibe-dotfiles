# `vibe-dotfiles` 운영 · 제약 · 장애 대응 (Runbook)

> 시각 아키텍처 지도는 [`docs/architecture-map.html`](architecture-map.html), 인터페이스 사전은 [`docs/interfaces.md`](interfaces.md), 설치·배포 절차는 [`docs/deployment.md`](deployment.md)를 참조합니다.

---

## 1. 핵심 운영 제약

| 제약 영역 | 상세 내용 |
| --- | --- |
| **개인컴 · 업무컴 환경 차이** | 저장소 설정은 두 기기에 동일하게 배포한다(`manifests/common.conf`). 머신별 차이는 ① `PERSONAL_PARA_ROOT`(개인컴만 export, 업무컴은 미설정으로 이중 볼트 가드레일 유지), ② 비커밋 로컬 목록(`vibe-tools/cmux-projects.local.txt`, `cmux-ops.local.txt`), ③ 비관리자 계정의 `/Applications` 쓰기 제한, ④ macOS 버전 제약(`thaw`는 macOS 26 이상)으로 한정한다. |
| **심볼릭 링크 충돌과 백업** | `safe_link`는 대상 경로에 기존 실파일·실폴더·다른 심링크가 있으면 `<경로>.bak.<YYYYMMDD_HHMMSS>`로 이동 후 링크를 만든다. 수동 편집본이 있다면 백업 파일에서 변경분을 회수한다. `backup.sh`는 이미 심링크된 항목을 건너뛴다. |
| **AI 하네스 관심사 분리 (SoC)** | 본 저장소는 시스템·터미널 인프라 전용이다. `CLAUDE-*.md`, Claude Code 훅, `settings.work.json`, `~/.local/bin/vibe-terminal`은 `vibe-ai-config`가 소유하며 본 저장소 `install.sh`는 외부 하네스 자산을 수정하지 않는다. |
| **Herdr 본체 패치 별도 관리** | `herdr/patches/*.patch`는 `herdr v0.9.5 (2ecf19a)` 기준 원문이며 `install.sh`가 자동 적용하지 않는다. 하단 외곽 5행 높이 제약 오류가 발생하면 본체 패치(`status-height.patch`) 적용 여부를 확인해야 한다. |
| **하단 상태 TUI 배치 범위** | `vibe-herdr bar ensure`는 작업 pane 1~2개 구성만 자동 재배치한다. 확대(zoom)된 탭, 상태 TUI 중복, 지원 범위 밖 분할에서는 기존 pane을 닫지 않고 안전 중단한다. |

---

## 2. 자주 발생하는 오류별 원인 · 조치 표

| 증상 / 오류 메시지 | 주요 원인 | 조치 방법 |
| --- | --- | --- |
| `머신 프로필은 <mode> 입니다. 대신 실행: ./install.sh <mode>` | `~/.config/vibe-dotfiles/profile`에 저장된 값과 다른 프로필 인자를 전달 | 안내된 프로필로 재실행하거나, 의도적 전환이면 `VIBE_PROFILE_SWITCH=1 ./install.sh <mode>` 실행 |
| `Brewfile` cask 설치 실패 (`sudo chgrp` 오류 또는 macOS 버전 미달) | ① 비관리자 계정에서 `/Applications` 수동 앱 adopt 시도, ② macOS 26 미만 환경에서 `thaw` 설치 시도 | ① 수동 설치 앱은 `manual_app?` 가드 확인 또는 `~/Applications` 수동 설치, ② `docs/deployment.md` §4의 `brew_packages` 스킵 명령으로 후속 단계 완료 |
| `현재 Herdr 소켓·탭 문맥 없음 — 실행 중인 세션은 변경하지 않았습니다` | Herdr 밖의 일반 터미널에서 `install.sh`를 실행해 `HERDR_SOCKET_PATH`·`HERDR_TAB_ID`가 비어 있음 | Herdr 내부 탭 셸에서 `herdr plugin link`, `herdr server reload-config`, `~/.config/herdr/vibe-herdr bar ensure --current` 순서대로 실행 |
| `herdr server reload-config` 실패 또는 플러그인 액션 무반응 | Herdr 서버 미기동, 소켓 경로 불일치, 또는 `vibe.top-alert` 미등록 | `echo "$HERDR_SOCKET_PATH"`로 소켓 존재 확인 후 `herdr plugin link "$HOME/Project/vibe-dotfiles/herdr/plugins/top-alert"` 재등록 및 `herdr server reload-config` 재실행 |
| `같은 탭의 상태 TUI를 이미 확인하고 있습니다` / `다른 상태 배치 명령이 실행 중입니다` | `herdr-bar-control.sh` 디렉터리 잠금(`$HERDR_SOCKET_PATH.vibe-bar-toggle.<tab>`) 또는 `vibe-herdr` 파일 잠금(`*.vibe-bar.lock`) 충돌 | 직전 명령 종료를 기다린 뒤 재실행. 비정상 종료로 빈 잠금 디렉터리가 남았으면 해당 잠금 디렉터리만 제거 후 `prefix+i` 재시도 |
| `임시 이동한 pane이 남아 있습니다` (`bar ensure` 실패) | 하단 재배치 중 레이아웃 검증·높이 측정 실패로 임시 탭(`status-bar-move`)에 pane이 남아 있음 | 오류 메시지가 출력한 `herdr pane move ...` 복구 명령을 그대로 실행해 원래 탭으로 복귀시킨 뒤 `vibe-herdr bar ensure --tab <ID>` 재시도 |
| `mise`·`uv` 도구 또는 `zsh` 알리아스(`gco`, `cmux-proj`, `lg`) 미반영 | 새 설정이 현재 셸 세션에 로드되지 않았거나 `~/.zshenv`·`~/.zshrc`에 source 누락 | `source ~/.zshenv` 후 `source ~/.zshrc` 실행. 누락 시 `./install.sh`의 `shell_config` 단계 재실행 |
| `command -v codex`가 기대와 다른 경로를 반환하거나 `cmux` 소켓 명령이 `broken pipe`로 실패 | ① cmux 내부에서는 `cmux-cli-shims`가 PATH 앞쪽에 위치, ② `socketControlMode=full` 적용 후 cmux 미재시작 | ① `/opt/homebrew/bin/codex --version`으로 실제 바이너리 확인, ② `cmux.json` 링크 확인 후 cmux 앱 1회 완전 재시작 |
| Dock 뱃지가 표시되지 않거나 `osascript` `-10000` 오류 | 호출 터미널의 responsible process에 macOS **접근성(Accessibility)** 권한 누락 (FDA 불필요) | 시스템 설정 → 개인정보 보호 및 보안 → 손쉬운 사용에서 실행 터미널 앱 허용 후 `bash ~/.config/bin/dock-badges.sh --slack`으로 단건 확인 |

---

## 3. 설치 · 업데이트 후 점검 체크리스트

- [ ] `./install.sh <mode> --dry-run`이 오류 없이 종료되고 `INSTALL_STEPS` 22개와 `CONFIG_LINKS`가 출력된다.
- [ ] `ls -la ~/.config/herdr/ ~/.config/ghostty/ ~/.tmux.conf ~/.gitignore_global`에서 끊어진 심볼릭 링크나 의도치 않은 `.bak.*` 덮어쓰기가 없다.
- [ ] `source ~/.zshrc` 후 `which nvim`, `which mise`, `which herdr`, `which uv`가 정상 경로를 가리킨다.
- [ ] `~/.config/herdr/vibe-herdr config-check`가 종료 코드 0과 JSON 설정 요약을 반환한다.
- [ ] Herdr 내부 탭에서 `prefix+i`(한글 `prefix+ㅑ`)로 하단 상태 TUI가 작업 pane을 닫지 않고 열리고 닫힌다.
- [ ] `~/.config/herdr/vibe-herdr notify --test blocked` 실행 시 Hammerspoon 상단 중앙 알림이 표시된다.
- [ ] `git status --short`로 저장소 루트에 의도치 않은 수정이나 임시 파일이 남지 않았는지 확인한다.
