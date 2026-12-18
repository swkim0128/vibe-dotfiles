# `vibe-dotfiles` 시스템 아키텍처 지도 {#vibe-dotfiles-map}

`vibe-dotfiles`는 macOS 터미널·셸·Herdr 런타임을 `install.sh`와 심볼릭 링크로 호스트에 배치하는 독립 인프라 저장소입니다.

- 선언형 설치기 `install.sh`가 `manifests/common.conf`와 `Brewfile`을 읽어 도구 설치와 홈 경로 심볼릭 링크를 일괄 반영합니다.
- Herdr 설정(`herdr/config.toml`), Rust 실행기(`vibe-herdr`), 플러그인(`vibe.top-alert`)이 호스트 `~/.config/herdr/`와 소켓으로 연결됩니다.
- 이 페이지는 시각 지도 전용이며, 명령·매핑 사전은 `docs/interfaces.md`, 설치 절차는 `docs/deployment.md`, 장애 대응은 `docs/runbook.md`에 분리했습니다.

@answer scope="vibe-dotfiles · macOS 호스트 연결 및 Herdr 제어 흐름"
@meta locale=ko style=product

## 저장소 구성 요소와 호스트 시스템은 어떻게 연결되나? {#system-topology}

@architecture id=repo-host-arch title="vibe-dotfiles 구성 요소와 macOS 호스트 런타임 연결"
| role frontend | GUI · 셸 진입점 |
| role backend | 설치기 · 실행기 · 유틸리티 |
| role database | 선언 매니페스트 · 설정 파일 |
| role messagebus | 런타임 소켓 · 이벤트 버스 |
| role external | 외부 도구 · 호스트 앱 |
| manifests | Brewfile · common.conf | database |
| zsh_src | zsh/ (env · aliases) | database |
| ghostty_src | ghostty/ · cmux/ | database |
| herdr_src | herdr/ (vibe-herdr · top-alert) | backend |
| bin_utils | bin/ (bar-control · work-board) | backend |
| installer | install.sh + install-steps.sh | backend |
| host_shell | ~/.zshrc · ~/.local/bin | frontend |
| host_gui | ~/.config/ghostty · cmux | frontend |
| host_herdr_cfg | ~/.config/herdr/ | database |
| herdr_socket | Herdr 소켓 ($HERDR_SOCKET_PATH) | messagebus |
| hammerspoon | Hammerspoon (herdr-alert.lua) | external |
| manifests > installer | 단계·패키지 |
| installer > host_shell | source·툴 |
| installer > host_gui | 심볼릭 링크 |
| installer > host_herdr_cfg | 빌드·링크 |
| zsh_src > host_shell | source |
| ghostty_src > host_gui | 설정 상속 |
| herdr_src > host_herdr_cfg | 바이너리·플러그인 |
| bin_utils > host_herdr_cfg | 제어 스크립트 |
| host_herdr_cfg > herdr_socket | JSON-RPC | emphasis |
| host_shell > herdr_socket | CLI 조회 |
| host_herdr_cfg > hammerspoon | notify 알림 | dashed |

@steps id=topology-steps
| step-manifests | Brewfile · common.conf | `INSTALL_STEPS` 22개 단계와 `CONFIG_LINKS`, Homebrew·npm·uv 패키지 정본을 선언합니다. | repo-host-arch | manifests |
| step-installer | install.sh + install-steps.sh | 프로필을 검증하고 `safe_link`로 기존 파일을 백업한 뒤 호스트 경로에 심볼릭 링크를 생성합니다. | repo-host-arch | installer |
| step-shell | ~/.zshrc · ~/.local/bin | `zsh/env.zsh`와 `zsh/aliases.zsh`를 source하며 `mise` shim과 `uv` 전역 도구를 PATH에 노출합니다. | repo-host-arch | host_shell |
| step-gui | ~/.config/ghostty · cmux | Ghostty 테마·D2Coding 폰트 설정을 배치하고 cmux가 같은 설정을 상속합니다. | repo-host-arch | host_gui |
| step-herdr-cfg | ~/.config/herdr/ | `cargo build --release` 산출물 `vibe-herdr`, `herdr/config.toml`, `bar.json`, `bin/herdr-bar-control.sh`를 연결합니다. | repo-host-arch | host_herdr_cfg |
| step-socket | Herdr 소켓 ($HERDR_SOCKET_PATH) | `herdr` CLI와 `vibe-herdr`가 탭 레이아웃 조회·분할·플러그인 팝업을 JSON-RPC로 제어합니다. | repo-host-arch | herdr_socket |
| step-hs | Hammerspoon (herdr-alert.lua) | `vibe.top-alert`가 `pane.agent_status_changed`를 받으면 `vibe-herdr notify`를 거쳐 상단 알림을 띄웁니다. | repo-host-arch | hammerspoon |

## Herdr 하단 상태 TUI 제어와 알림은 어떤 순서로 동작하나? {#herdr-runtime-flow}

@sequence id=herdr-control-seq title="Herdr 하단 상태 TUI 토글·보장 및 에이전트 알림 시퀀스"
| role frontend | 사용자 · Herdr 키맵 |
| role backend | 플러그인 · 제어 스크립트 · Rust 실행기 |
| role messagebus | Herdr 서버 소켓 |
| role external | Hammerspoon UI |
| actor keymap | herdr/config.toml | frontend |
| actor plugin | vibe.top-alert | backend |
| actor control | bar-control.sh | backend |
| actor runner | vibe-herdr | backend |
| actor server | Herdr 소켓 | messagebus |
| actor hs | herdr-alert.lua | external |
| phase | 1. 하단 상태 TUI 열기·닫기 (prefix+i / prefix+ㅑ) |
| keymap | plugin | plugin_action: vibe.top-alert.toggle-bar | emphasis |
| plugin | control | bash bin/herdr-bar-control.sh (환경변수 문맥 전달) |
| control | server | herdr pane list / process-info / layout 검증 |
| server | control | 탭 pane 목록·vibe-herdr view PID·하단 배치 반환 | return |
| control | runner | 미배치 시 vibe-herdr bar ensure --tab <ID> | emphasis |
| runner | server | layout.export + plugin.pane.open + layout.set_split_ratio |
| server | runner | 하단 전체 폭 분할 및 vibe-herdr view 실행 확인 | return |
| phase | 2. 에이전트 상태 변경 알림 (pane.agent_status_changed) |
| server | plugin | 이벤트 발생: pane.agent_status_changed |
| plugin | runner | vibe-herdr notify 실행 |
| runner | hs | 상단 중앙 알림 payload 전달 | emphasis |

@steps id=herdr-flow-steps
| flow-keymap | herdr/config.toml | 사용자가 `prefix+i` 또는 `prefix+ㅑ`를 누르면 `vibe.top-alert.toggle-bar` 액션을 호출합니다. | herdr-control-seq | keymap |
| flow-control | bar-control.sh | `~/.config/herdr/bar-control.sh`가 소켓 잠금으로 중복 실행을 막고 `vibe-herdr view` 실프로세스를 대조합니다. | herdr-control-seq | control |
| flow-ensure | vibe-herdr | 하단 TUI가 없으면 `bar ensure --tab`으로 작업 pane을 보존한 채 `bar.json` 기준 하단 분할을 생성합니다. | herdr-control-seq | runner |
| flow-server | Herdr 소켓 | `$HERDR_SOCKET_PATH`에서 `plugin.pane.open`과 비율 설정을 처리하고 기존 TUI가 있으면 닫습니다. | herdr-control-seq | server |
| flow-alert | herdr-alert.lua | 에이전트가 완료되거나 입력 대기 상태가 되면 `vibe-herdr notify`가 Hammerspoon 상단 중앙 알림을 띄웁니다. | herdr-control-seq | hs |
