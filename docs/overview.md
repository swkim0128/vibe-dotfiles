# `vibe-dotfiles` 한눈에 보기

`vibe-dotfiles`는 macOS 개발 환경의 셸·터미널·에디터·Herdr 런타임을 단일 저장소에서 선언형으로 배포하는 독립 인프라 dotfiles입니다. 외부 AI 하네스(`vibe-ai-config`)와 관심사를 분리해 어떤 Mac에서도 `./install.sh` 한 번으로 터미널 인프라를 재현합니다. 시각 구성도는 [architecture-map.html](./architecture-map.html)을 참조하세요.

## 핵심 구성

| 영역 | 주요 경로 | 역할 |
| --- | --- | --- |
| 셸 | `zsh/` (`env.zsh`, `aliases.zsh`) | 비대화형·대화형 공용 환경변수(`mise` shim, `UV_PYTHON`)와 단축 명령·Herdr 패널 제목 고정 |
| 터미널 | `ghostty/`, `cmux/` | Ghostty 테마(Catppuccin Macchiato)·D2Coding 폰트 설정 및 cmux 상속·소켓 제어 |
| 멀티플렉서·런타임 | `herdr/` (`runtime/`, `plugins/top-alert/`) | Herdr 키맵, Rust 실행기 `vibe-herdr`, 하단 상태 TUI 및 에이전트 알림 플러그인 |
| 유틸리티 | `bin/` (`herdr-bar-control.sh`, `work-board.py`) | Herdr 하단 TUI 토글·검증, 무-LLM 업무 상태판, 문서 리뷰 팝업, Dock 뱃지·AI 사용량 수집 |
| 패키지·설치 | `Brewfile`, `manifests/common.conf`, `install.sh` | Homebrew·npm·uv 패키지 정본과 개인·업무 기기 공통 심링크·빌드 일괄 배포 |

## 핵심 동작 흐름

1. `./install.sh [work|personal]`이 `manifests/common.conf`와 `Brewfile`을 읽어 도구를 설치하고 `safe_link`로 `~/.config/*`·`~/.zshrc` 등에 심볼릭 링크와 `source` 라인을 배치합니다.
2. `herdr_config` 단계가 `herdr/runtime` Rust 바이너리(`vibe-herdr`)를 릴리즈 빌드해 `~/.config/herdr/vibe-herdr`에 연결하고 `vibe.top-alert` 플러그인을 등록합니다.
3. Herdr 탭에서 `prefix+i`(한글 `prefix+ㅑ`)를 누르면 `vibe.top-alert.toggle-bar`가 `bin/herdr-bar-control.sh`를 거쳐 `vibe-herdr bar ensure`를 호출해 작업 pane을 보존한 채 하단 상태 TUI를 배치·토글합니다.
4. 에이전트 상태가 바뀌면(`pane.agent_status_changed`) `vibe.top-alert`가 `vibe-herdr notify`를 실행해 Hammerspoon(`herdr-alert.lua`) 상단 중앙 알림을 띄웁니다.

## 코드 지도

- `install.sh` · `lib/install-steps.sh`: 프로필 검증, 드라이런(`--dry-run`), `safe_link` 및 설치 단계 실행기
- `zsh/`: `~/.zshenv`·`~/.zshrc`에 연결되는 환경변수(`env.zsh`)와 알리아스·함수(`aliases.zsh`)
- `ghostty/`: Ghostty 및 cmux가 상속하는 테마·폰트·렌더링 설정(`config`)
- `herdr/`: `config.toml`, Rust 워크스페이스 `runtime/`(`vibe-herdr`), `plugins/top-alert/`, 본체 패치 `patches/`
- `bin/`: `work-board.py`, `herdr-bar-control.sh`, `document-review-popup.sh`, `dock-badges.sh` 등 실행 스크립트
- `Brewfile`: CLI·에디터·AI CLI·GUI 앱 정본 (`manual_app?`·`user_appdir?` 가드 포함)

## 모르면 헷갈리는 함정

- **`vibe-herdr` 수정 후 수동 반영 필요**: `herdr/runtime/` 코드를 고친 뒤에는 `mise exec -- cargo build --locked --release --manifest-path herdr/runtime/Cargo.toml`로 재빌드하고, Herdr 내부 셸에서 `herdr server reload-config`를 실행해야 반영됩니다.
- **`Brewfile` macOS 버전·권한 제약**: `thaw`는 macOS 26 이상이 필요하며, 비관리자 계정은 `/Applications` 쓰기가 막혀 `brew bundle`이 실패할 수 있습니다(세부 우회법은 [deployment.md](./deployment.md) 참조).
- **심링크 대상 충돌 주의**: `safe_link`는 기존 실파일이나 다른 링크를 `<경로>.bak.<타임스탬프>`로 이동한 뒤 교체하므로, 로컬 수동 수정본이 있다면 백업 파일에서 확인해야 합니다.
