# Herdr 화면 표시

## Slack 멘션 알림

업무 Mac의 Slack 멘션 LaunchAgent는 `vibe-herdr slack-mentions`를 주기적으로 실행한다. 실행기는 Aside의 로그인된 업무 프로필로 본인을 직접 멘션한 새 메시지를 확인해 상단에 `Slack 멘션 있음`을 표시한다.

하단 TUI는 저장된 최근 감지 상태에 따라 `Slack 멘션 있음` 또는 `Slack 멘션 없음`을 표시한다. 메시지 본문과 채널은 표시하지 않는다. 초기 상태를 아직 읽을 수 없는 경우에는 멘션 문구를 생략한다. 조회와 알림 전달이 정상 종료된 뒤에만 조회 기준을 갱신한다.

`herdr/config.toml`과 표시 실행기는 공통 `herdr_config` 단계에서 `~/.config/herdr/`에 파일별 심링크로 배포한다. `herdr/runtime/`의 Rust 실행기를 `cargo build --locked --release`로 빌드한 뒤 `vibe-herdr`를 연결한다. Cargo는 공통 mise 설정의 Rust에서 제공한다. HUD adapter에는 Python 3.11 이상이 필요하다.

설치는 파일 배포 뒤 실행 중인 화면 반영까지 시도한다. 실제 `HERDR_SOCKET_PATH` 소켓과 `HERDR_TAB_ID`가 있는 Herdr 실행 셸에서 설치하면 해당 서버의 플러그인을 등록하고 `herdr server reload-config`, `~/.config/herdr/vibe-herdr bar ensure --current`를 순서대로 실행한다. 현재 탭의 기존 작업 프로세스·분할을 보존하며 하단 TUI를 만들거나 재사용한다. 문맥이 없으면 기본 세션을 선택하지 않고 후속 명령을 출력한다. 플러그인 등록·reload 실패 시 다음 반영은 보류하고, TUI 배치 실패는 파일 배포와 구분해 경고한다. 설치 종료가 모든 실행 중 화면의 반영 완료를 뜻하지는 않는다.

재사용한 TUI는 실행 중인 바이너리를 유지하므로 새 실행기 변경 반영은 미확인으로 보고한다. 공식 부모가 연결된 Codex pane에서 `~/.config/herdr/vibe-herdr bar ensure --current --parent-current --relaunch`로 명시 교체할 수 있다. 설치는 부모 대화를 추정하거나 AI CLI를 다시 실행하지 않는다. Herdr 본체 높이 패치도 자동 설치하지 않으며, 목표 높이를 지원하지 않으면 해당 TUI 배치는 미완료로 남는다.

현재 화면 재현에는 `herdr/config.toml`의 `status_indicators="symbols"`, `theme.name="terminal"`과 같은 저장 설정 외에 실행 중인 Herdr 본체·표시 실행기·등록 플러그인을 구분해야 한다. 설정 파일 일치나 PATH 링크 변경만으로 실행 중인 본체가 교체되지는 않는다. 같은 Ghostty 설정은 공통 `gui_config` 단계의 `ghostty/config`로 배포하며 실제 터미널의 테마·폰트 반영은 해당 기기에서 확인한다.

`prefix+i`·`prefix+ㅑ`는 `vibe.top-alert.toggle-bar`를 통해 기존 `bin/herdr-bar-control.sh`를 호출한다. 현재 탭에 상태 TUI가 없으면 기존 `bar ensure`로 준비하고, 하나 있으면 pane·terminal·PID·전체 폭 하단 배치를 다시 확인해 해당 상태 TUI만 닫는다. 플러그인의 `bar` action은 같은 helper의 `ensure`로 준비·재사용하며 `tui`는 설치된 표시 실행기를 사용한다. 중복 TUI·문맥 불일치·배치/프로세스 변경은 생성·종료 없이 중단한다. 12행 확대나 본체 패치 빌드·배포는 이 연결에 포함하지 않는다. 본체 반영은 [패치 안내](../herdr/patches/README.md)를 따르며, Git 반영과 각 기기의 플러그인 설치·실제 키 동작 확인은 구분한다.

시스템 지표·Dock 알림·시각은 하단 상태 TUI에서 확인하고, AI pane 제목에는 경로·브랜치·모델·작업 제목을 보고한다. workspace·tab·pane 이름과 agent의 `working/blocked/done/idle/unknown` 상태는 sidebar에서 확인한다. workspace마다 반복되던 시스템 지표 행은 제거했으며 공용 sys_* metadata 갱신은 유지한다. `done`은 Herdr의 관측 상태이며 요청 큐의 완료 상태를 뜻하지 않는다.

Ace가 기존 Codex MCP에 등록돼 있으면 하단 알림에 미읽음 여부를 표시한다. 조회는 화면 렌더링과 분리해 여러 TUI가 공유하는 캐시를 최대 1분에 한 번 갱신한다. 캐시에는 조회 시각과 상태만 저장하고 알림 내용과 읽음 상태는 변경하지 않는다. 성공한 0건은 `Ace 미읽음 없음`, 조회 오류는 `Ace 조회 실패`로 표시한다.

- 시스템 지표와 HUD는 5초마다 갱신한다. `CPU~`는 `ps %cpu`의 프로세스 평균 합을 논리 CPU 수로 나눈 근삿값이며 순간 CPU 측정치와 다르다. RAM은 active+wired+compressor 페이지의 GiB, 배터리는 `pmset` 값을 표시한다.
- Dock은 기존 5초 갱신에서 원샷 수집기를 필요할 때만 호출한다. Herdr 전용 캐시는 `~/.cache/vibe/herdr/`이며 같은 Herdr의 여러 TUI·상태 갱신은 잠금과 5초 TTL을 공유한다. 상주 수집기나 tmux 명령을 실행하지 않는다. 상태 JSON의 `ok`·수집 시각·마지막 성공 시각으로 성공한 빈 결과(`알림 0건`), 수집 실패, 미수집, 30초 이상 오래된 성공 값을 구분한다. 실패할 때 이전 성공 데이터를 보존하되 현재 성공처럼 표시하지 않는다.
- CodexBar는 `vibe-herdr usage`를 명시적으로 실행할 때 공식 앱의 `Contents/Helpers/CodexBarCLI usage --provider codex --source cli`를 사용한다. 60초 캐시와 최대 8초 제한을 적용하며 중복 조회는 파일 잠금으로 막는다. 캐시는 표시 문자열과 시각만 저장한다. 조회 실패 시 최근 성공 값을 최대 5분 동안 `~나이s`와 함께 표시하고, 이후 `CB 오래됨`으로 바꾼다. 성공 이력이 없으면 미설치·시간초과·조회실패를 표시한다. `CODEXBAR_CLI`로 설치 경로를 지정할 수 있다. 5초 주기 명령에서는 조회하지 않는다.
- 긴 cwd와 뱃지는 셀 폭으로 줄이고 tmux 서식·제어 문자는 제거한다. 좁은 화면에서는 Herdr가 하단 우측 영역을 숨길 수 있으며 sidebar의 compact 상태 표시는 유지된다.
- 에이전트 카드 첫 줄은 기존 상태 아이콘과 탭 이름을 표시한다. 둘째 줄의 일반 작업 설명은 실제 `agent_status=working`일 때만 표시한다. 확인된 큐·요청의 작업명을 우선하고, 연결할 수 없으면 Codex가 직접 보고한 작업 제목을 사용한다. 내용이 없거나 대화 ID·미확인 문구뿐이면 빈 값으로 두며 모델명·경로로 채우지 않는다. 대기·유휴·완료·질문 상태에서는 일반 작업 설명을 비우고 기존 질문 표시와 필수 안내는 유지한다. 전체 cwd는 패널 제목 또는 `herdr pane get <패널 ID>`의 `foreground_cwd`에서 확인한다. 빈 토큰 행의 실제 높이 제거는 설치된 Herdr 렌더러에서 별도로 확인해야 한다.
- 작업명은 이미 발행된 요청 관측 또는 하단 TUI가 성공적으로 읽은 큐의 짧은 중계값을 사용한다. 신원이 다르거나 관측이 만료·모호하면 Herdr에서 확인된 상태나 `작업 미확인`을 표시한다. 사이드바를 위한 별도 큐 조회는 없다.

HUD는 공식 `agent_session`의 전체 native ID와 실제 전경 CLI PID, pane 셸의 프로세스 계보, 시작 시각, terminal ID와 socket inode를 확인한 뒤 읽는다. 제목·cwd·최근 대화로 연결을 추정하지 않는다. 현재 등록된 dashboard 훅 경로 또는 `VIBE_DASHBOARD_HUD_SCRIPT`에서 기존 HUD 모듈을 찾아 `configure(load())`와 기존 Docker 저장소 어댑터를 사용한다. 호스트의 과거 원장으로 우회하지 않는다. 60초가 지난 HUD는 미확인으로 처리한다.

`vibe-herdr status --sidebar-only`가 시스템 수집·workspace metadata·프로젝트 제목을 갱신한다. 활성 workspace의 AI pane에 native 대화 참조가 없으면 이미 읽은 pane 목록과 socket inode를 확인해 Rust에서 `HUD 미연결`을 보고한다. 참조가 있으면 HUD 저장소의 공식 API가 Python 모듈이므로 `hud.py`만 별도 프로세스로 최대 2초 호출한다. `VIBE_HERDR_HUD_ADAPTER`로 해당 adapter 경로를 지정할 수 있다. 주기 실행과 알림 전달은 Rust가 담당한다. 기존 `status.py`와 `plugins/top-alert/notify.py`는 호환·기존 검사 자료로 보존하며 설정과 플러그인은 실행하지 않는다.

표시 metadata는 의미 상태를 변경하지 않고 15초 후 만료된다. native ID가 없으면 `HUD 미연결`, 연결·PID·저장소 검증이 실패하면 `HUD 연결 미확인`을 표시한다. 실제 관측이 없는 서브·요청 수를 0으로 만들지 않는다. 대화 연결에는 하네스 저장소의 Herdr SessionStart 배포와 사용자 훅 신뢰가 필요하다. 기존 대화에 새 SessionStart가 없으면 연결 여부는 미확인으로 남는다.

스페이스 둘째 줄은 `state_icon`과 `$agent_counts`를 표시한다. 기존 5초 수집에서 pane 목록을 한 번 읽어 인식된 에이전트만 스페이스별로 센다. `W/B/D/I/?`는 working/blocked/done/idle/unknown이며, done은 응답 종료를 뜻한다. 일반 셸은 제외한다. 정상 수집한 0개는 `W0 B0 D0 I0 ?0`, 수집 실패는 `집계 실패`로 구분한다. 표시 실행기 전체가 중단되면 15초 후 집계 토큰이 사라지고 상태 아이콘은 남는다. 폭이 부족하면 기존 토큰 렌더러가 줄여 표시한다. 두 줄·공백 1행·배경·역할·선택 강조는 유지한다.

영역·항목 구분선은 `herdr/patches/sidebar-dividers.patch`의 본체 변경이 필요하다. 각 항목 뒤에 선 1행을 추가하고 설정된 공백은 보존한다. 그 간격을 렌더링·스크롤·선택 항목 표시에서 함께 사용하며 선에는 항목 클릭 좌표를 만들지 않는다. New 위 선은 높이가 부족하면 생략하고 기존 New–Agents 경계와 드래그 좌표를 유지한다. 가로선과 사이드바·본문 사이의 전체 높이 세로선은 기존 팔레트의 회색 `overlay1`을 사용한다. 현재 Catppuccin에서는 `#7f849c`로 배경 `#24273a`와 구별한다. 세로선은 기존 마지막 전용 열을 사용하며 본문이나 항목 폭을 추가로 차지하지 않는다. 본체 설치 링크를 바꿔도 이미 실행 중인 클라이언트 코드는 바뀌지 않는다.

검증: `cargo clippy --locked --manifest-path herdr/runtime/Cargo.toml -- -D warnings`, `python3 -B tests/test_herdr_display.py`. 기존 Python 검사는 HUD 검증 계약과 이관 전 동작을 확인한다. 실제 Rust 실행·설정 검사·reload는 Herdr 안의 기존 제어 셸에서 수행한다.

2026-12-03 둘째 줄 조건 변경은 기존 dotfiles 실행 셸에서 `python3 -B tests/test_herdr_display.py` 43건과 `herdr config check`가 각각 종료코드 0으로 통과했다. 다른 로컬 변경을 보존해 설치된 stage의 작업 설명 조건과 설정 토큰만 반영했고, `herdr server reload-config`는 종료코드 0·`status=applied`·진단 없음으로 끝났다. 공식 `pane list`에서 작업 중인 dotfiles의 설명 유지와 idle·done의 작업 토큰 부재를 확인했다. 첫 줄 설정·탭·terminal ID는 유지했다. 빈 행 높이 제거, 질문 상태의 실제 화면, 전체 대기→작업 중→완료 화면 전환은 미확인이다. Herdr 본체와 기존 작업 대화는 재시작하지 않았다. 원격쓰기와 push는 수행하지 않았다.

### 두 기기의 동일 설정 반영 확인

vibe-dotfiles는 개인·업무 구분 없이 같은 전체 설정을 배포한다. Herdr도 `manifests/common.conf`의 같은 `herdr_config` 단계와 설정 링크를 사용하며, 저장된 기기 식별값으로 설정을 선별하지 않는다. 사이드바는 등록된 프로젝트 경로, Git 프로젝트 루트, 현재 경로 순으로 실제 경로를 확인해 Codex를 묶는다. 같은 경로에 Codex가 하나면 프로젝트명을 표시한다. 여러 개면 pane label, 같은 pane·terminal의 agent 별칭, 기존 제목 순으로 표시한다. 두 번째 줄에는 공식 대화 ID의 끝 12자리와 프로젝트명을 표시한다. 공식 ID가 연결되기 전에는 pane ID를 표시한다. 기존 label·별칭·제목과 Herdr의 상태·탭 이동 계약은 그대로 쓴다.

Catppuccin 본문색으로 제목을 강조하고 상태 아이콘에는 Herdr의 기본 색을 적용한다. 포커스와 탐색 모드의 선택 배경은 서로 다른 톤을 사용한다. Git 동기화, 설정 배포, 화면 반영은 각각 실제 결과를 확인한다.

각 기기의 실제 dotfiles 경로에서, Herdr의 보이는 실행 셸로 다음 명령을 각각 실행한다. `<mode>`는 `~/.config/vibe-ai-config/profile`의 `work` 또는 `personal`이다.

```bash
herdr status
git rev-parse HEAD
ls -l ~/.config/herdr/config.toml ~/.config/herdr/hud.py ~/.config/herdr/vibe-herdr
bash install.sh <mode>
herdr config check
herdr pane list
herdr agent list
```

설치기는 release 빌드와 파일별 링크 뒤 현재 세션의 설정을 reload한다. 이미 링크된 소스의 변경만 선택 반영할 때는 `mise exec -- cargo build --locked --release --manifest-path herdr/runtime/Cargo.toml` → `herdr config check` → `herdr server reload-config`를 각각 실행한다. 5초 주기 갱신 전후의 `pane.list`에서 `sidebar_title`·`sidebar_context`·`sidebar_task`와 원래 label·terminal ID·실제 agent 상태를 비교한다. 역할 지정에는 해당 기기의 `herdr pane rename` 또는 `herdr agent rename`을 사용한다. API가 `agent.list`를 지원하지 않으면 pane label과 기존 제목을 사용한다. 화면 표시와 실기 확인은 기기별로 기록한다.

## 개인용 빠른 실행 버튼

하단 TUI의 버튼 행 왼쪽에서 작업 상세 버튼 뒤에 `이어서 진행`·`변경 설명`·`코드 리뷰`·`검증`·`상황 저장`이 이어진다. 남은 폭에 다섯 버튼이 들어가지 않으면 `[a 더보기]`를 표시한다.

버튼은 마우스 클릭으로 요청을 접수한다. `a` 또는 `Tab`을 누르면 동작 화면이 열리고 `Tab`·`Shift+Tab`·좌우 방향키로 선택한 뒤 `Enter`로 접수할 수 있다. 동작 화면에서 `Esc`는 상태 화면으로 돌아가며, 상태 화면의 `q`·`Esc`는 기존대로 TUI를 닫는다. 좁은 화면에서는 선택 항목 주변의 표시 가능한 버튼만 그리며, 숨은 항목이나 리사이즈 전 좌표로는 접수하지 않는다. 접수 상태·실패 사유가 길면 상태 화면으로 돌아와 알림 행의 좌우 스크롤로 읽는다.

버튼 이름과 전달 문구는 `herdr/runtime/view.json`의 `actions.buttons`에 둔다. 이 파일은 기존 표시 설정처럼 Rust 빌드에 포함되므로 문구 변경도 재빌드와 해당 TUI의 명시 재실행 뒤 반영된다. 실행 중인 화면에 JSON 저장만으로 반영되는 동적 설정은 아니다.

사용자가 버튼을 누르면 TUI의 기존 부모 scope를 기준으로 공식 Codex 대화 UUID, 실제 pane·terminal·socket 세대, TUI·부모 CLI PID와 시작 시각·프로세스 계보·cwd를 다시 확인한다. 확인 후 `codex queue --thread <UUID> --message <문구> -C <확인한 cwd>`를 argv 배열로 한 번 호출한다. 이는 사용자가 누른 버튼의 입력 접수이며 에이전트 간 전달 경로를 바꾸지 않는다. `--resume`·패널 키입력·자동 재전송은 사용하지 않는다. 접수 중 중복 클릭을 막고, 성공은 `접수됨`으로 표시한다. 접수 성공은 실행·작업 완료를 뜻하지 않는다.

부모 연결이 없거나 달라지면 발신하지 않고 Codex 패널에서 사용할 `~/.config/herdr/vibe-herdr bar ensure --current --parent-current --relaunch`를 안내한다. 기존 scope를 직접 고치거나 대화를 추정하지 않는다. 버튼의 연결 확인은 서브 목록 API의 성공 여부와 별개이며 TUI 자체의 Herdr 문맥을 사용한다. Codex 도구 셸에 `HERDR_*`가 없다는 이유만으로 연결을 대신 만들지 않는다. 현재 부모의 공식 `agent_session`이 없다면 버튼은 사용할 수 없으며, 과거 scope나 대시보드의 현재 부모 조회 성공만으로 이를 해제하지 않는다.

## plain codex 시작별 문맥 전달

`zsh/aliases.zsh`의 `codex` 함수는 입력 인자를 그대로 `vibe terminal launch codex`에 넘긴다. 기존 런처가 현재 터미널의 실제 문맥을 확인한 뒤 해당 실행에 필요한 환경변수와 소켓 설정을 전달하며, 함수는 provider 분기·고정 ID·환경변수 복사 로직을 갖지 않는다. 런처는 PATH의 실제 Codex 실행파일을 찾으므로 셸 함수를 다시 호출하지 않는다. `--help`·`--version` 등 문맥이 필요 없는 유지관리 호출은 기존 런처의 예외를 따른다.

정본을 불러오는 새 Zsh부터 `codex`·`codex resume ...`에 적용된다. 이미 열린 셸은 사용자가 `source ~/Project/vibe-dotfiles/zsh/aliases.zsh`로 함수를 다시 읽은 뒤 사용할 수 있다. 이번 구현에서는 셸 재로드·Codex 시작을 실행하지 않았다. 명시적으로 기존 실행파일을 사용할 때는 `command codex ...`로 함수를 우회한다. 이 경로는 시작별 문맥을 전달하지 않으므로 문맥 없는 셸에서 런처를 대신 사용한 것과 같다고 볼 수 없다.

이미 실행 중인 Codex·공유 daemon·현재 대화에는 소스 수정으로 환경변수가 소급 적용되지 않는다. 시작별 변수 전달은 SessionStart가 정확한 대화 소유권을 입증하는 것과도 별개다. 공유 daemon에서 공식 연결을 입증하지 못하는 경우의 부모 연결 보류와 기존 검증을 유지한다.

## Yazi 팝업과 Helix 배경

`Ctrl+b` 또는 `Ctrl+Space`를 누른 뒤 `Tab`을 누르면 현재 작업 폴더에서 Yazi가 중앙 80% 크기의 팝업으로 열린다. 파일 탐색 화면에서 `q` 또는 `Esc`로 종료하면 원래 화면으로 돌아온다. 검색·이름 변경 등의 입력창에서 `Esc`는 기존 취소 동작을 유지한다. Herdr 내장 팝업을 사용하므로 탭 분할을 추가하지 않는다. 기본 `prefix+e`의 스크롤백 편집 기능은 유지한다. 팝업 정본은 `herdr/config.toml`이며 적용은 실행 중인 Herdr 셸에서 `herdr server reload-config`로 한다. Yazi 키맵 정본은 `yazi/keymap.toml`이며 `~/.config/yazi/keymap.toml`에 연결한다. 이 키맵은 일반 셸에서 실행한 Yazi에도 적용되며 다음 Yazi 실행부터 읽힌다. 사용자가 2026-11-14 새 단축키와 팝업 동작을 확인했다. 이후 추가한 `Esc` 종료는 실제 입력 미검증이다. [Herdr 공식 설정 안내](https://herdr.dev/tui/docs/configuration/#custom-command-keybindings) · [Yazi 공식 키맵 안내](https://yazi-rs.github.io/docs/configuration/keymap)

Helix 정본은 `helix/config.toml`과 `helix/themes/catppuccin_mocha_terminal.toml`이다. 공통 `helix_config` 단계가 두 파일을 `~/.config/helix/` 아래 같은 구조로 연결하고 기존 파일은 타임스탬프 백업으로 보존한다. 내장 Mocha를 상속하고 편집 영역의 글자색만 지정해 터미널 기본 배경을 사용한다. 메뉴·상태줄·선택 색상은 내장 테마를 따른다. Helix 25.07.1의 [테마 병합](https://github.com/helix-editor/helix/blob/25.07.1/helix-view/src/theme.rs#L125)과 [깊이별 교체](https://github.com/helix-editor/helix/blob/25.07.1/helix-loader/src/lib.rs#L175)에 따라 `ui.background` 항목 전체가 교체되므로 상속한 `bg`가 남지 않는다. 새 Helix 실행부터 적용되며 이미 열린 편집기는 사용자가 `:config-reload`로 반영할 수 있다.

## 프로젝트 선택 팝업

`Ctrl+b` 또는 `Ctrl+Space` 뒤에 `f`를 누르면 기존 프로젝트 선택기를 중앙 80% × 60% 팝업으로 연다. `sessionizer-paths.txt`의 기존 검색 범위와 fzf 선택 함수를 재사용하며, 선택하면 현재 Herdr 작업공간에 해당 경로의 별도 셸 탭을 연다. 취소하면 새 탭을 만들지 않는다. AI CLI나 편집기는 자동 실행하지 않으며 기존 작업 패널·분할은 유지한다. 호출은 기존 `vibe fzf --window`이며 tmux의 같은 명령은 기존 동작을 유지한다. 설정 reload 뒤 단축키·선택·취소의 실제 동작은 사용하며 확인한다.

Herdr 팝업에는 일반 패널의 `HERDR_PANE_ID`가 없다. 선택 후에는 공식 `HERDR_ACTIVE_PANE_ID`·`HERDR_ACTIVE_TAB_ID`·`HERDR_ACTIVE_WORKSPACE_ID`를 같은 소켓의 실제 패널 목록과 대조해 원래 작업공간을 확인한다. 일반 패널 문맥을 가정하면 선택 화면은 열려도 탭 생성 단계에서 중단된다. 문맥이 없거나 달라지면 다른 작업공간을 추정하지 않고 생성하지 않는다.

## 용어·기능 매핑 팝업

`Ctrl+b` 또는 `Ctrl+Space` 뒤에 `m`을 누르면 용어 매핑 트리 TUI를 90% 크기의 팝업으로 연다. `prefix+?`는 Herdr 기본 도움말을 유지한다. `m`은 확인한 Herdr 기본·사용자 바인딩과 겹치지 않는다.

정본은 하네스 `docs/skill-trigger-map.md`다. 기존 `~/.config/vibe-tools/vibe.sh` 링크로 하네스 위치를 찾고 `scripts/term-map.mjs`가 열 때 직접 읽는다. 왼쪽은 「사용자 용어와 도메인 경계」의 용어 구분, 「1.12 저장 글 정리와 개인관리 자료 조사」의 호출·조건, 「1.3 계획 / 디버깅」·「1.5 업무 관리」의 기존 작업 관리 매핑을 분류 트리로 보여준다. 오른쪽은 선택한 항목의 의미·자연어 호출 표현·기존 연결 수단과 정본을 표시한다. 별도 내용 정본이나 실행 기능은 없으며 새 기능명·재개 명령을 만들지 않는다.

`main`·`personal`·`research`·`document`·`worker`는 요청을 나누고 배정·취합하는 조율 스레드이며, 실제 구현을 맡는 내장 `worker`는 실행 leaf다. 개인 큐와 라우터의 전용 개발·검증 스레드는 각각 `vibe-agent-workspace`·`vibe-agent-router`에서 작업하고 기존 조사·문서 탭은 유지한다. 역할·경로·호출의 상세 매핑은 위 정본에서 읽으며 이 문서에 복제하지 않는다.

`↑↓`·`j/k`로 선택하고 `←→`·`h/l` 또는 `Enter`로 분류를 접거나 펼친다. 자식에서 왼쪽을 누르면 부모로 이동한다. `Enter`는 연결된 명령을 실행하지 않는다. `PgUp/PgDn` 또는 `Shift+J/K`로 오른쪽의 긴 설명을 스크롤한다. `r`은 정본을 다시 읽으며 `Esc/q`는 닫는다. 72열보다 좁으면 위쪽 트리·아래쪽 상세로 바뀌고, 매우 작은 화면에서는 창 크기 안내를 표시한다. 종료·중단 신호에서 커서·raw 모드·대체 화면을 복구한다. Node 내장 기능만 사용하며 이미지 프로토콜·Graphviz·Yazi는 이 팝업에 필요하지 않다.

설치 연결은 공통 `herdr_config` 단계의 `~/.config/herdr/term-map-popup.sh` 링크다. 기존 PNG용 Yazi 설정과 링크 선언은 제거하며 과거 사용자 캐시는 삭제하지 않는다. 수동 실행은 보이는 셸에서 `bash ~/.config/herdr/term-map-popup.sh`로 한다. 키 설정은 Herdr 실행 셸의 `herdr server reload-config`로 반영한다. 실제 화면 표시와 키 조작·리사이즈 검증은 구분해 보고한다.

Instapaper 최신화의 확정 기능명은 **저장 글 정리**, 호출 표현은 **저장 글 정리해**다. 정본의 「1.12 저장 글 정리와 개인관리 자료 조사」에서 범위와 이전 표현을 확인한다. 같은 문서 상단의 「사용자 용어와 도메인 경계」에서 프로젝트·레포·작업경로, 작업공간·작업탭·작업패널의 구분을 확인한다. 이 팝업은 매핑을 보여주며 기능을 자동 실행하지 않는다.

## Dock 알림의 환경별 독립 실행

공통 원샷 `bin/dock-badges.sh`의 인자 없는 호출은 cmux가 쓰던 global 캐시 계약을 유지한다. `--slack`은 stdout만 반환하며 캐시를 바꾸지 않는다. tmux와 Herdr는 각각 `--backend tmux`, `--backend herdr`를 명시해 캐시·상태·잠금·PID 경로를 분리한다. 기본 cache root는 `~/.cache/vibe`이고 `VIBE_CACHE_DIR`로 바꿀 수 있다. 하위 경로·파일명·TTL·표시 문구·collector 설치 경로는 `vibe-tools/dock-badges.json`에 정의하며 Rust는 빌드에 포함한다. JSON 변경은 Rust 재빌드가 필요하다.

tmux는 `~/.cache/vibe/tmux/`에 기록하는 기존 poller를 사용하고 tmux 클라이언트에만 Slack 증가 알림을 전달한다. Herdr는 `~/.cache/vibe/herdr/`의 상태만 표시하며 tmux poller나 tmux 알림 전달에 의존하지 않는다. 한쪽의 종료·수집 실패·접근성 권한 문제는 다른 쪽의 캐시나 실행 상태를 덮지 않는다. 접근성 조회 자체는 같은 공통 스크립트를 사용하지만 호출한 환경의 권한으로 각각 수행한다.

설치 목록은 공통 collector와 tmux poller를 `~/.config/bin/`에 연결한다. JSON은 기존 `~/.config/vibe-tools` 디렉터리 링크에 포함된다. 2026-11-11에는 이 두 링크와 Rust release 빌드만 반영하고 현재 업무·개인 하단 TUI를 다시 열었다. 실제 Herdr 상태가 `ok:true`로 갱신돼 두 TUI에서 Slack·Notion 뱃지가 표시됐다. cmux의 설정·global 캐시는 변경하지 않았다. tmux 설정 정본은 교체했지만 실행 중인 tmux에 주입하거나 전체 설정을 reload하지 않았으며 다음 정상 tmux 로드부터 전용 poller·표시 경로를 사용한다.

## 상단 중앙 알림

Hammerspoon과 로컬 Herdr 플러그인 `vibe.top-alert`로 완료·응답 필요 알림을 화면 상단 중앙에 표시한다. Herdr 본체는 수정하지 않으며 하단 전용 pane도 만들지 않는다. 기존 Herdr 팝업은 중복 표시를 막기 위해 `ui.toast.delivery = "off"`로 설정한다.

- 정적 정의: `hammerspoon/herdr-alert.json`의 위치·글꼴·색상·표시 시간과 `herdr/plugins/top-alert/herdr-plugin.toml`의 이벤트·명령 매핑.
- 실행: `vibe-herdr notify`가 `pane.agent_status_changed` 이벤트의 `done`·`blocked`만 Hammerspoon 로컬 IPC에 전달하고, `hammerspoon/herdr-alert.lua`가 canvas로 알림을 그린다. 이벤트 문자열은 Lua의 십진 byte escape로 전달하며 stdin을 닫고 5초 제한과 UUID 응답 검사를 적용한다. `hs`는 PATH 또는 사용자·공용 Applications에서 찾는다. 가로 중앙을 유지하고 메뉴 막대 아래 작업 영역에서 JSON의 `position.topMargin`(기본 16px)만큼 내려 표시한다. 완료는 초록 4초, 응답 필요는 노랑 8초다. 새 알림은 이전 알림을 대체한다.
- 완료 알림은 `ashop 작업 완료`처럼 실제 작업탭 이름을 표시한다. 탭 이름이 숫자 기본값이거나 비어 있으면 프로젝트명, AI 대화 제목 순으로 사용한다. 이름이 겹치면 작업공간이나 대화 정보를 한 줄 덧붙인다. 클릭하면 알림에 기록된 Herdr 세션의 에이전트 패널로 이동한다. 세션이나 패널의 대상이 바뀌면 클릭을 거부한다. `blocked`는 기존 응답 필요 알림을 표시한다.
- 카드는 상태색 제목과 중립색 보조 본문을 표시한다. 글씨 13pt, 여백 8px, 테두리 1px, 최대 너비 520px을 사용한다. 제목이 길면 이름을 줄이고 `작업 완료`는 남긴다. 상단 여백은 16px이다.
- 설치: `Brewfile`에 Hammerspoon을 선언하고 `hammerspoon_config` 단계로 `~/.hammerspoon/`에 파일별 링크를 만든다. `herdr_config`는 현재 Herdr 문맥이 있을 때 플러그인 경로를 등록한다. 첫 설치 후 Hammerspoon을 실행해 초기 질문에 답한다. 설정을 읽으면 로그인 시 자동 실행이 활성화된다. 기존 설정 파일은 설치기의 백업 규칙을 따른다. 설치기는 파일 배포와 실행 중 반영을 구분하고 Hammerspoon 실행·메뉴 Reload Config 안내를 출력한다. 기존 자동 재로드 수단이 없어 실행 중 반영은 미확인으로 남긴다.
- 설정 변경: JSON 또는 Lua 변경 후 Hammerspoon 메뉴의 Reload Config를 사용한다. 수동 시험은 `herdr plugin action invoke test --plugin vibe.top-alert`, 실행 결과는 `herdr plugin log list --plugin vibe.top-alert`로 확인한다. Hammerspoon이 종료되거나 IPC 설정 로드에 실패하면 알림은 전달되지 않으며 실패가 플러그인 로그에 남는다.

이 연결은 Herdr 알림을 새로 생성한다. Slack 등 다른 앱의 기존 macOS 알림 위치를 옮기지 않는다. 외부 서비스로 데이터를 보내거나 제3자 알림 플러그인을 내려받지 않는다. 공식 동작 근거: [hs.canvas](https://www.hammerspoon.org/docs/hs.canvas.html), [hs.ipc](https://www.hammerspoon.org/docs/hs.ipc.html), [Herdr 플러그인](https://herdr.dev/tui/docs/plugins/).

## 상태 TUI와 팝업 비교

같은 플러그인의 `tui`와 `popup`은 `vibe-herdr view`를 실행한다. 주기 명령과 같은 시스템·Dock 수집 함수를 사용하며, 5초마다 실제 값을 갱신하고 q 또는 Esc로 닫을 때까지 유지한다. 8행 이하 pane에서는 CPU·RAM·배터리와 날짜·시각을 마지막 줄에 함께 표시하고, 알림을 그 바로 위에 붙여 두 줄 전체를 하단 정렬한다. 날짜·시각은 줄 끝에 보존한다. 1행이면 지표·시각 행만 남기며 폭이 좁아지면 지표부터 줄이고 시각의 뒷부분을 우선 보존한다. 마지막 줄에는 줄바꿈을 출력하지 않아 화면이 밀리지 않는다. 크기 변경은 이미 수집한 값으로 즉시 다시 그리며 추가 수집하지 않는다. 높은 TUI·팝업의 기존 배치는 유지한다. 두 배치·팝업 크기(68×16)는 플러그인 manifest에, 색상과 compact 행 순서·하단 정렬은 빌드에 포함하는 `herdr/runtime/view.json`에 분리했다. 정의를 변경하면 실행기를 다시 빌드한다.

Herdr 안의 실행 셸에서 다음 명령으로 연다. TUI의 workspace는 현재 대상 ID를 지정하고 팝업은 활성 pane을 기준으로 연다.

```bash
herdr plugin pane open --plugin vibe.top-alert --entrypoint tui --workspace <workspace-id> --focus
herdr plugin pane open --plugin vibe.top-alert --entrypoint popup --focus
herdr plugin pane open --plugin vibe.top-alert --entrypoint tui --placement split --target-pane <pane-id> --direction down --no-focus
```

위 명령은 수동 비교용이다. 설치 시에는 현재 Herdr 탭 문맥이 있을 때 기존 `bar ensure --current`로 하단 배치를 보장한다. 문맥이 없으면 실행할 후속 명령만 안내한다.

compact에서도 `view.json`의 개별 색을 적용해 CPU는 파랑, RAM은 보라, BAT는 초록으로 표시한다. 문구 길이를 먼저 제한한 뒤 색을 입혀 좁은 화면에서도 제어 코드가 잘리지 않게 한다. 기본 Herdr v0.9.5의 비율 상한 0.9에서는 전체 81행 중 하단이 외곽 8행·내부 6행으로 제한됐다. 2026-11-11 세밀한 비율 지원 패치가 반영된 서버에서 업무·개인 첫 탭의 하단을 각각 비율 0.9382716·외곽 5행·내부 3행으로 적용했다. 전체 폭과 작업 분할·Codex 프로세스를 보존했고 실제 터미널 버퍼도 공백 없이 내용 3행을 반환했다. 사용자 클라이언트의 실제 화면 연결과 API 기하 확인은 구분한다.

## 하단 상태 위치 고정

하단 알림은 Dock 수집 원본의 모든 앱과 개수를 표시한다. 한 줄 폭을 넘으면 `↔`가 나타나며, 상태 TUI에 포커스를 둔 채 좌우 방향키로 전체 내용을 읽을 수 있다. Home 키는 처음으로 돌아간다. 알림 이동은 지표·시각과 부모 대화 연결에 영향을 주지 않는다.

Herdr에서 `prefix+i` 또는 `prefix+ㅑ`를 누르면 현재 탭의 상태 TUI를 토글한다. 없으면 호출한 Codex를 부모로 지정해 기존 `bar ensure` 경로로 준비하고, 하나 있으면 실제 실행 경로·`view` 인자·PID·terminal과 전체 폭 하단 배치를 확인한 뒤 해당 TUI만 닫는다. 여러 TUI가 있거나 호출 문맥이 달라졌으면 변경하지 않는다. 기존 Codex 대화는 재시작하지 않으며 높이는 기존 runtime 계약을 유지한다. 공식 부모 연결이 없으면 TUI를 열어도 작업 목록 조회는 미확인으로 남는다.

```bash
~/.config/herdr/vibe-herdr bar ensure --current
~/.config/herdr/vibe-herdr bar ensure --current --parent-current
~/.config/herdr/vibe-herdr bar ensure --tab <tab-id>
```

`--current`는 플러그인 또는 Herdr 셸의 실제 탭 문맥이 필요하다. 문맥이 없는 셸에서는 탭 ID를 명시한다. 위치를 다시 맞출 때 같은 명령을 사용한다. 설치 시 현재 탭에 한 번 적용하며 상주 감시는 하지 않는다.

상태 TUI는 실제 실행 파일 경로와 `view` argv로 확인한다. 올바른 전체 폭 하단 배치는 작업 pane 수와 무관하게 재사용한다. 새 배치·위치 복원은 작업 pane 1~2개인 탭에서 지원하며, 임시 탭으로 프로세스를 보존해 이동한 뒤 원래 작업 분할의 방향·비율을 복원한다. terminal ID와 셸·Codex/Claude PID를 확인하고 기존 작업 pane을 닫거나 다시 실행하지 않는다. 동시 실행은 세션별 파일 잠금으로 막는다. 상태 TUI가 여러 개거나 확대된 탭·지원하지 않는 분할이면 변경 전에 중단한다. 실패 시 현재 pane 확인과 재실행 명령을 출력하고, 임시 이동한 pane이 남으면 먼저 원래 탭으로 복귀하는 구체적인 명령을 안내한다.

내용 행 수·테두리 행 수·작업 pane 최소 행 수·허용 비율과 플러그인 entrypoint·위치 정의는 빌드에 포함되는 `herdr/runtime/bar.json`에 둔다. 실행기는 실제 탭 높이에서 목표 비율을 계산하고 적용 후 외곽 행 수와 전체 폭을 다시 확인한다. 작은 화면은 기존 작업 분할의 비율까지 고려해 최소 높이를 보존할 수 없으면 변경 전에 중단한다. 허용 비율을 벗어나는 화면도 자동 보정으로 성공 처리하지 않는다. 키 문법은 [공식 플러그인 문서](https://herdr.dev/tui/docs/plugins/#keybindings)를 따른다. 설치 후 플러그인 등록과 설정 reload를 적용하면 사용할 수 있다.

세밀한 비율 지원 패치는 `herdr/patches/status-height.patch`에 보존한다. 기준은 Herdr `v0.9.5`·commit `2ecf19a`이며 `src/layout.rs`의 두 비율 정규화 경로를 0.01~0.99로 맞춘다. 해당 기준 소스와 다른 변경을 보존하는 별도 checkout에서 패치 적용 가능 여부를 확인한 뒤 사용한다. 이 파일의 보관이나 dotfiles 설치는 Herdr 본체 빌드·배포를 수행하지 않으며 실제 서버 반영과 별개다. 다른 버전이나 다른 컴퓨터에는 해당 서버의 소스·빌드·프로세스 보존 배포 절차가 필요하다. 설치기의 자동 다운로드·자동 본체 빌드는 추가하지 않는다.

현재 통합 후보에 함께 적용된 Shift+Y 들여쓰기 제거 변경도 `herdr/patches/copy-dedent.patch`에 5개 파일의 diff 원문으로 보존한다. 높이 패치와 적용 범위가 겹치지 않으며 기준 버전·별도 본체 반영 조건은 [패치 안내](../herdr/patches/README.md)를 따른다.

Go To의 한글 이동 후보는 `herdr/patches/goto-hangul.patch`에 보관한다. 목록에서는 기존 `navigate_pane_down = ["j", "ㅓ"]`, `navigate_pane_up = ["k", "ㅏ"]`를 재사용하고 화살표도 유지한다. 검색 칸에서는 이 이동 바인딩을 적용하지 않으며, 한영 자동변환이 켜져 있어도 ASCII 요청을 해제해 이전 입력 소스를 복원한다. 검색 중 Esc는 목록으로 돌아가고 다음 Esc는 창을 닫는다. 자동변환 on/off의 입력·전환 요청 회귀 19건과 release·프로토콜22 호환을 확인했다. 2026-11-27 후보를 설치해 새 클라이언트 연결까지 성공했으나 터미널 I/O 오류로 분리됐다. 기존 화면은 유지했으며 지속 화면 적용과 실제 macOS 한영 전환은 미검증이다.

## 탭·패널 이름 점검과 실행 탭 대응

하단 TUI는 모든 workspace의 탭 중 이름이 `작업 · `·`exec · `으로 시작하는 탭만 점검한다. 점검 대상 접두는 `view.json`의 `names.tab_prefixes`, 실행 탭 접두는 `names.exec_prefix`에 둔다. 그 탭에 속한 패널의 label과 패널 제목은 탭 이름과 같아야 한다. 실행 탭은 `exec · <스레드>`와 같아야 한다. 패널 제목은 공식 `terminal_title_stripped`에서 앞쪽 스피너 기호를 걷어 낸 값이며, 제목이 없으면 label만 비교한다. 매핑 JSON에 상주 패널로 기록된 실행 탭 패널과 TUI 자신은 비교하지 않는다. 탭 이름이 접두만 있거나 모델명을 포함하면 탭 단위로 한 번만 보고하고 그 탭의 패널은 판정하지 않는다.

불일치는 네 사유로 나눈다. 판정 순서는 다음과 같다.

1. 불일치 값에 `names.model_patterns`의 모델명 정규식이 걸리면 `모델명 잔존`이다. 이 목록은 사유 분류에만 쓴다.
2. label이 없거나, 규칙 접두가 아니거나, 탭 종류(작업·exec)와 접두가 다르면 `라벨 형식 위반`이다.
3. label은 맞고 에이전트가 없는 셸 패널의 제목만 다르면 `셸 제목 원복`이다.
4. 나머지는 `탭·패널 이름 다름`이다.

실행 탭 대응은 `vibe terminal exec-tabs` JSON을 그대로 읽는다. 명령이 실패하면 `vibe-terminal exec-tabs`로 다시 시도한다. 명령 목록과 4초 제한은 `names.exec_commands`·`names.exec_timeout_seconds`에 있으며 새 매핑 로직은 없다. 매핑의 `ok`·`orphan` 실행 탭과 `unmapped` 탭에서 ` ·N` 순번을 뗀 같은 이름이 둘 이상이면 분할로 센다. `orphans`·`unmapped` 수의 합은 정리 대상이다. 현재 스레드는 부모 Codex 패널 또는 TUI 자신의 탭이다. 상세에는 그 스레드의 실행 탭 이름·매핑 상태·살아 있는 상주 패널 수와 실행 중 여부를 표시한다. 실행 중 여부는 해당 실행 탭 패널들의 공식 `pane.process_info`에서 셸 외 전경 프로세스가 있는지로 판단한다.

수집은 기존 화면 루프 안에서 `names.interval_seconds`(기본 30초)마다 백그라운드 스레드로 한 번 실행한다. 공식 `tab.list`·`pane.list`(전체 workspace), exec-tabs 명령 한 번, 현재 스레드 실행 탭의 `pane.process_info`를 읽는다. 별도 프로세스·상주 폴러는 없다. 요청마다 `HERDR_SOCKET_PATH`에 새로 연결하므로 소켓이 교체돼도 다음 수집부터 새 서버 목록을 읽는다.

정상이면 아무 행도 차지하지 않는다. 이상이 있으면 알림 행 왼쪽에 `이름 불일치 N`·`exec 분할 N`·`exec 정리 대상 N`을 ` · `로 이어 붙인다. exec 명령이 실패하면 그 자리만 `exec 조회 실패`로 바뀌고 이름 점검은 계속한다. Herdr 목록을 읽지 못하면 `이름 조회 실패`다. 요약은 알림에 20칸 이상을 남길 수 있을 때만 붙이며, 좁으면 생략하고 상세로만 확인한다. 기본 7행과 하단 두 줄 배치는 그대로다. 색은 `names.color`에 둔다.

`n`(한글 입력 `ㅜ`)은 이름 점검 상세를 열고 닫는다. 열 때 즉시 한 번 다시 읽는다. 상세에는 탭·workspace ID·패널·에이전트, 현재 label·제목, 기대값, 사유와 권장 조치를 표시한다. 권장 조치는 `herdr pane rename <패널 ID> '<기대값>'`, Claude 대화의 `/rename <기대값>`, 셸의 `DISABLE_AUTO_TITLE` 중 해당하는 것이다. 이어서 exec 분할·정리 대상 목록과 현재 스레드의 실행 탭 정보를 보여 준다. `↑↓`·`j/k`·`ㅓ/ㅏ`로 스크롤하고 `n`·`Esc`로 닫는다. `t`·`a`는 상세를 닫고 해당 화면으로 바꾼다. TUI는 이름 변경·탭 닫기·병합·셸 설정 변경을 하지 않는다. 분할 탭과 정리 대상 탭 닫기는 원인 확인 뒤 사용자 확인으로만 진행한다.

### 셸 제목 고정 (T5)

`zsh/aliases.zsh`는 대화형 zsh가 `HERDR_PANE_ID`를 갖고 있고, 그 패널의 Herdr label이 `작업 · `·`exec · `으로 시작할 때만 제목을 고정한다. 이때 `DISABLE_AUTO_TITLE=true`(export 안 함)를 설정하고 제목을 label로 맞춘다. precmd 훅이 프롬프트마다 같은 제목을 다시 쓰므로 실행한 명령이 제목을 바꿔도 다음 프롬프트에서 돌아온다. 셸을 다시 시작해도 같은 조건으로 다시 적용된다. label은 셸 시작 때 `herdr pane get`으로 한 번 읽는다(`perl alarm` 1초 제한, `jq` 사용). Herdr 밖의 셸, label이 없거나 규칙 밖인 셸, 조회 실패·도구 미설치인 셸은 기존 oh-my-zsh 자동 제목을 그대로 쓴다. 셸이 시작된 뒤 패널 label을 바꾸면 그 셸은 이전 label을 계속 쓰므로 셸을 다시 시작한다. 새로 여는 zsh부터 적용되며, 이미 열린 셸은 `source ~/Project/vibe-dotfiles/zsh/aliases.zsh`로 적용할 수 있다.

### 검증 기록 (2026-12-08)

- 단위 검사: `cargo test --locked` 29건 통과(이름 점검 7건, 큐 진행률·평면 목록·알림 행 3건 신규). `python3 -B tests/test_herdr_display.py`는 신규 진행률 계약 1건을 포함한 44건 중 기존 단계 표시 검사 1건(2 subtest)이 실패한다. 이 실패는 작업 전 기준에서도 같았고 이번 변경과 무관하다.
- 별도 HOME으로 띄운 headless Herdr 서버 두 대에서 release 빌드를 확인했다. 확인 항목은 전부 일치, 모델명 잔존, 셸 제목 원복과 T5 재시작 고정, exec 분할·정리 대상, exec 조회 실패, 탭 이름 변경 직후 `n` 재조회, 57칸 좁은 폭의 요약 생략, 소켓 교체 후 새 서버 목록이다. headless 서버는 기존 PTY 크기를 바꾸지 않아서 좁은 폭은 처음부터 좁게 만든 분할 패널로 확인했다.
- 운영 Herdr 반영, 실제 클라이언트 화면, 큐 서버와 연결된 진행률 화면은 확인하지 않았다.

## 이 TUI에서 현재 작업과 부모 대화의 서브에이전트 보기

작업 목록 선택과 상세 스크롤은 `↓`·`j`·`ㅓ`로 아래, `↑`·`k`·`ㅏ`로 위로 이동한다. `Enter`로 선택한 작업을 열고 `t`·`Esc`로 목록으로 돌아온다.

기본 상세는 작업 목표·상태, 기록된 결과의 첫 문장, 다음 행동의 세 줄 요약이다. 긴 내용은 한 줄에서 줄이고 `v`로 전체 근거·산출물 경로·연결 정보를 펼친다. 펼친 화면은 기존 키로 스크롤하고 다시 `v`를 누르면 요약으로 돌아온다. 조회 실패 시에는 원인과 재연결 안내를 그대로 표시하며, 요약 열람으로 완료 확인을 대신하지 않는다.

완료(`done`)·취소(`cancelled`) 항목은 서버의 `queue-list`가 기본으로 숨긴다. TUI는 따로 거르지 않으며, `hud.py`의 완료·취소 필터는 회사 호환 모드(`company-list` 과도기 별칭)에서만 적용된다. 숨김은 표시에만 적용하며 원본 이력·상태·owner·`completion_confirmation`은 변경하지 않는다. 완료 이력은 큐 CLI로 조회한다. 목록에서 숨겼다는 이유로 사용자의 결과 검토나 완료 확인을 저장하지 않는다.

목록에서 `c`를 누르면 선택한 완료 작업의 상세와 확인 안내를 연다. 결과를 읽고 상세에서 다시 `c` 또는 확인 버튼을 선택한다. 저장 성공 응답을 받으면 즉시 해당 행을 치우고 인접한 작업을 선택하며, 다음 주기 조회에서도 숨김을 유지한다. 이전 요청 처리 중의 재입력은 대기 안내를 표시한다.

확인 저장 실패 시 요청 번호·종료 상태와 큐의 JSON `error` 사유를 알림 행에 표시한다. 오류 내용은 제어문자를 제거하고 240자로 제한하며, 구조화된 사유가 없으면 미확보로 남긴다. 일반 stderr 전체나 원문 기록은 표시하지 않는다.

기본 화면은 항상 펼친 7행이다. 작업 큐 표의 열은 `view.json`의 `queue.columns.labels`인 `요청번호·제목 | 업무 상태 | 중요도 | 직접 부모 | 단계 흐름`이며, 분류 열(`개인`·`업무`·`미설정`)이 업무 상태 뒤에 붙는다. `columns.context=false`(현재 기본값)이거나 폭이 좁으면 중요도·직접 부모 열을 빼고 `요청번호·제목 | 업무 상태 | 분류 | 단계 흐름`으로 그린다. 제목은 API의 `title`이며 없으면 `제목 없음`이다. 최상위 `classification`의 `personal`은 `개인`, `work`는 `업무`, `null`은 `미설정`이며 기기·cwd·제목·key·노트·출처로 추정하지 않는다. 업무 상태는 7상태 라벨(`대기`·`진행 중`·`확인 대기`·`조건 대기`·`보류`·`완료`·`취소`)과 색으로 표시하고, 서버 라벨이 상태와 맞지 않으면 그 응답 전체를 거부한다. 각 셀은 폭에 맞춰 말줄임하며 긴 원문·실행 상태·단계 근거는 상세에서 읽는다.

정렬은 서버 순서를 그대로 쓴다. TUI는 다시 정렬하지 않는다. 서버(2026-12-09 D8 개정)는 상태 → 우선순위(수동 → 긴급 → 중요) → 접수 시각으로 정렬한 트리 목록을 주며, 하위는 상위 바로 아래에 이어진다. 하위 행은 `display_depth`만큼 들여 쓰고(단계당 2칸, 최대 4단계) 제목 앞에 `↳`를 붙인다. 직접 부모는 직접 부모 열 `#N 제목`으로 확인한다. 직접 부모 열이 없는 배치에서 부모가 같은 화면에 없으면 `[상위 #N]`, 상위가 숨겨져 최상위로 올라온 행은 `[조상 #N]`을 붙인다. `display_depth`가 없는 이전 서버는 `parent_queue_id`가 있으면 1단계로 본다. `manual_priority=first`인 행은 제목 앞에 `↑` 표식을 붙인다(위치는 서버가 정한다). 표식 문자는 `queue.progress.manual_priority_mark`에 둔다.

상위 행의 진행률은 서버 `progress = {numerator, denominator, percent, complete}`를 그대로 `상위 · 2/5 40%`로 표시한다. `complete=false`는 원천 하위 목록이 미확정이라는 뜻일 뿐이므로 percent를 가리지 않고 뒤에 ` · 하위 목록 미확정`을 붙인다. denominator가 0이거나 percent가 null(이전 서버의 미완전 응답)이면 `—`로 표시한다. 직접 부모 열이 있으면 그 열에 표시한다. 없으면 하위가 있는 상위 행만 제목 칸의 ID 뒤에 `[상위 · 2/5 40%]`로 붙이고 제목은 최소 8칸을 남긴다. 폭이 모자라면 `queue.progress.drop_order`(기본 `incomplete`→`ratio`) 순서로 줄이고, 그래도 넘치면 생략한다. 상세에는 생략 없이 표시한다. `hud.py`는 percent가 0~100 숫자 또는 null인지, denominator 0일 때 null인지, `complete=true`이면서 하위가 있을 때 숫자인지만 확인한다. `complete=false`와 percent 숫자 조합(새 계약)과 percent null 조합(이전 서버)을 모두 허용한다.

표시 대상은 12건 제한 없이 페이지로 읽는다. `↑↓`로 선택하며 화면에 들어오지 않는 행은 선택에 맞춰 다음 묶음으로 보인다. 작업 행 클릭 또는 `Enter`로 선택한 요청의 상세를 연다. 알림은 왼쪽·시스템 지표는 오른쪽의 한 줄로, 버튼은 맨 아래 전용 줄로 고정한다. 상세 화면과 동작 메뉴도 본문 영역에서만 열려 하단 두 줄을 가리지 않는다. `[t 작업 상세]`는 선택한 작업의 상세를 열거나 닫고, 오른쪽에는 기존 동작 버튼을 둔다. 폭이 좁으면 동작 버튼은 `[a 더보기]`로 모은다. 기존 5행 외곽 구성보다 작업영역이 4행 줄어드는 배치는 사용자가 선택했다.

`1 현재 대화`·`2 전체 큐` 전환은 제거했다. 공개 CLI `vibe-agent-workspace queue-list --all [--tool codex --conversation-id <ID>] --json`을 4초 제한으로 한 번 읽는다. `PATH`와 `~/.local/bin`에서 정식명을 찾지 못한 경우에만 같은 순서로 호환 이름 `vibe-request-queue`를 찾는다. 조회 실패 시 구명으로 재시도하거나 이전 API로 전환하지 않는다. 서버가 돌려준 건수·대기 건수·조회 시각을 표시한다. 목록 선택과 실행권한은 별개다. 다른 배정 대화의 항목은 조회 전용이며 요청 버튼과 완료 확인은 선택 요청의 배정이 현재 연결 대화와 일치할 때만 사용할 수 있다. 조회를 위해 owner를 바꾸거나 재배정하지 않는다. 이 목록은 AI 대화 전체의 실시간 현황이나 Codex 입력 전달 큐가 아니다.

통합 큐 행의 상태는 위 업무 7상태 라벨을 사용한다. `deferred`→`검토 보류`, `changes_requested`→`수정 요청` 표기는 이전 요청형 목록 경로(`view`가 `company`·`unified`가 아닌 응답)의 상세에만 남아 있다. 작업번호·문구로 상태를 추측하지 않으며 숨김으로 기존 검토 판단을 변경하지 않는다.

단계 흐름은 해당 요청에 고정된 정의와 같은 판본의 실행 상태를 사용한다. 새 요청은 큐의 공통 7단계(접수→요구 확인→계획→테스트 설계→실행→검증→완료 보고)를 기본으로 가진다. 정의·실행 기록이 없는 과거 요청도 같은 목록 스냅샷에서 확인한 `common-workflow`를 표시용 틀로 재사용한다. 이때 모든 단계는 `?` 미확인이고 상세에는 `공통 기준 · 실제 단계 기록 없음`을 표시한다. 과거 요청의 실제 정의·실행·완료 기록을 새로 저장하지 않는다. 공통 정의도 관측되지 않으면 단계 미기록으로 남긴다. 목록에서는 단계 이름과 기호로 간결하게, 상세에서는 상태 문구까지 표시한다. 단계 완료는 `completed_stages`와 근거를 사용하며 공통 계획·테스트 설계의 `not-applicable: 사유` 근거는 `— 해당 없음`으로 구분한다. 현재 단계의 사용자/의존 대기는 `Ⅱ`, 실패는 `!`, 미확인은 `?`다. 명시한 기존 작업별 정의와 판본 불일치 표시는 보존하며 큐done·working·열람만으로 단계 완료나 승인을 추정하지 않는다.

완료 단계는 초록, 현재 단계는 청록, 대기는 노랑, 실패는 빨강, 예정·미확인은 회색으로 표시한다. 선택한 작업 행은 반전 표시하며 기호와 상태 문구를 함께 남긴다. 알림은 노랑, CPU·RAM·배터리는 기존 파랑·보라·초록 설정을 사용한다.

작업 정보는 공개 `vibe-agent-workspace queue-list --all ... --json`의 읽기 스냅샷을 사용한다. 부모 공식 대화가 연결되면 실제 도구·전체 thread ID와 cwd를 검증한다. 현재 TUI의 PID·pane·terminal·socket 세대가 일치하지만 부모의 `agent_session`이 없으면, 소유자 인자 없이 공개 목록만 읽는다. 이때 thread·binding을 만들지 않으며 private HUD와 부모용 사이드바 캐시를 읽거나 갱신하지 않는다. TUI scope가 없거나 불일치하면 조회를 중단한다.

연결된 하단의 `task.top_level_bar`는 높이를 유지하고 `번호 | 분류 | 상태 | 제목` 순서로 표시한다. 앞 세 열은 왼쪽에 맞추고 제목만 남은 폭을 쓴다. 헤더는 한 줄 전체에 고대비 색과 굵기를 적용하며 `NO_COLOR`에서는 굵기와 밑줄만 쓴다. 업무·개인·미분류 최상위 행은 서버 순서를 유지한다. 빈 목록과 조회 실패는 구분한다. 하단 클릭은 포커스만 옮긴다. `↓/j/ㅓ`, `↑/k/ㅏ`로 선택하고 Enter로 읽기 전용 팝업을 연다.

팝업 왼쪽 목록은 클릭과 같은 이동 키를 지원한다. 오른쪽 첫 줄은 선택한 요청의 업무 정의와 판본에 따라 현재 단계(▶)를 중심으로 줄인다. ✓는 명시된 완료, ?는 미확인이다. 업무 정의가 없을 때만 정의 ID와 판본이 일치하는 실행 기록을 사용한다. 업무 상태와 실행 상태는 따로 표시한다. 제목과 핵심 정보 아래에는 원문 문단을 유지하고, 하위 작업이 여럿일 때만 폭에 맞춰 표로 정렬한다. `f`로 전체·업무·개인을 전환하고 좌우 방향키로 본문을 스크롤한다. Esc로 닫으면 마지막 선택과 필터, 스크롤 위치가 유지된다.

하단 목록은 기존 연결 검증을 사용하며 조회 간격은 20초다. 팝업은 하단의 조회 스냅샷을 받아 사용하며 공개 `results by-task`로 이 스냅샷의 최상위 결과 요약만 한 번 조회한다. 결과 조회 실패는 오른쪽에 표시한다. `task.top_level_bar`를 끈 기존 화면의 상호작용은 아래와 같다.

각 항목에 포함된 정의·실행·산출물·완료 단계 기록으로 같은 단계흐름을 만들며, 다른 대화의 `show/definition-show/execution-show`를 소유자 가장으로 호출하지 않는다. dashboard가 사용하는 다른 큐와 합치지 않는다. 목록의 선택 ID에 해당하는 요청만 상세로 열고 `running`을 세부 단계나 진척으로 추정하지 않는다. 과거 정의·실행 기록이 없으면 미기록으로 남기며 읽기 과정에서 완료 단계를 생성하지 않는다.

`t`로 작업 상세를 열고 위·아래 방향키로 전체 thread ID·대기사유·현재 단계/판본/시도의 실제 결과·산출물 판본/원문 참조/최신 확인 결정·다음 행동을 읽는다. `t`·`Esc`는 요약으로 돌아간다. 상세의 `s`는 기존 부모 서브 관측을 별도로 펼치며, `a` 동작 메뉴와 알림·시스템 행은 유지한다. 열람·접수·실행 상태를 승인·완료로 처리하지 않는다. raw stdout/stderr는 표시하지 않으며, 판본·시도가 유효하고 현재 단계와 일치하는 `kind=result`만 결과 근거로 사용한다.

조회 실패·부모 미연결·scope 불일치·원천 기록 시각 미확인·오래된 기록을 구분한다. 확인 시각은 조회한 시각이며 기록의 갱신을 뜻하지 않는다. 없는 세부 단계·확인·갱신 시각은 미기록으로 남기고, 대기 중 다음 행동은 저장된 재개 조건을 우선한다. 새 실행기 빌드 후 아래 기존 명시 교체 경로로 해당 view만 반영하며, scope 파일 직접 수정·Herdr 본체 교체·다른 TUI 종료는 하지 않는다.

서브에이전트 행은 부모 Codex pane을 명시한 TUI에서만 켠다. 부모 대화 ID는 Herdr의 공식 `agent_session`에서 읽으며 cwd·제목·포커스·최근 대화로 추정하거나 직접 입력하지 않는다. 같은 탭의 다른 Codex와 다른 workspace의 서브에이전트는 합치지 않는다.

```bash
~/.config/herdr/vibe-herdr bar ensure --tab <tab-id> --parent-pane <parent-codex-pane-id>
~/.config/herdr/vibe-herdr bar ensure --tab <tab-id> --parent-pane <parent-codex-pane-id> --relaunch
~/.config/herdr/vibe-herdr view --parent-pane <parent-codex-pane-id>
```

첫 명령은 새 하단 TUI를 만들 때만 연결한다. 기존 TUI가 있으면 `scope_requires_relaunch`를 반환하고 그대로 보존한다. 명시한 `--relaunch`는 기존 전체 폭 하단을 대상으로만 교체한다. 먼저 기존 TUI에서 목표 높이 지원을 확인하고 그 아래 새 TUI를 만든다. 새 실행·scope·작업 분할과 프로세스를 확인한 뒤 기존 TUI 하나만 닫아 분할을 합친다. 기존 작업 pane을 이동하거나 다시 만들지 않아 여러 작업 pane이 있는 탭에서도 사용할 수 있다. 기존 TUI를 닫기 전 검증이 실패하면 기존 TUI는 유지하고 식별 가능한 새 TUI만 정리한다.

`--parent-current`는 단축키의 `HERDR_PLUGIN_CONTEXT_JSON.pane_id` 또는 셸의 `HERDR_PANE_ID`에 명시된 호출 pane만 부모로 선택한다. 두 값이 함께 있고 다르면 중단한다. 공식 Codex 참조가 없는 셸에서 호출하면 Codex pane에서 같은 단축키를 사용할 것을 안내하며 다른 pane을 추정하지 않는다. 기존 scope가 현재 공식 부모·TUI·PID·terminal·socket과 정확히 같을 때만 기존 ensure 경로로 재사용한다. scope가 없거나 다르면 `scope_requires_relaunch`를 유지하며 자동 재연결·교체하지 않는다. 명시 `--parent-pane`의 재연결 계약과 부모 옵션 없는 명령의 기존 동작은 유지한다.

`view` 명령은 Herdr가 제공하는 해당 pane 문맥 안에서 실행하며, `HERDR_PANE_ID` 또는 `HERDR_PLUGIN_CONTEXT_JSON.pane_id`가 없으면 연결 미확인으로 남는다. Herdr 서버 handoff로 socket 세대가 바뀌면 이전 scope는 무효이므로 공식 부모 참조를 확인한 뒤 `--relaunch`로 명시적으로 다시 연결한다.

이 기능을 지원하는 하단 목록에 직접 `Ctrl+r`을 보내면 해당 프로세스가 설치된 새 실행기로 `exec`한다. 탭·패널·PID·터미널과 부모 연결을 유지하며 포커스를 바꾸지 않는다. 목록 선택과 스크롤은 초기화된다. 자동 갱신은 없다.

대상은 `~/.config/herdr/vibe-herdr view`로 시작한 하단이다. 기존 연결 기록과 현재 부모·하단 식별자가 일치해야 한다. 새 설치 링크는 사용자 소유의 `~/.local/share/herdr/custom/<판본>/` 안에 전용 `hud.py`와 함께 있는 실행기를 가리켜야 한다. 팝업이 열렸거나 조회 중이면 갱신하지 않는다. 지원 이전 판본은 이 키를 처리하지 못하므로 다음 정상 시작부터 사용할 수 있다.

API 주소는 `--api-url <URL>` > `VIBE_SUBAGENTS_API_URL` > 기존 등록 producer 경로에서 불러온 `config.load()['port']` 순으로 정한다. 설정만 읽으며 legacy HUD 모듈이나 저장소의 `configure()`는 호출하지 않는다. 마지막 경로는 `VIBE_DASHBOARD_CONFIG`·`VIBE_DASHBOARD_PORT`와 기존 설정 파일을 따른다. 훅 등록이 없을 때는 환경변수의 포트 또는 사용자 소유 설정 파일(기본 `~/.config/vibe-dashboard/config.toml`)의 최상위 `port`만 읽는다. 등록이 모호하거나 설정 파일에 그룹·기타 쓰기 권한이 있으면 중단한다. 주소는 loopback HTTP만 허용하며 proxy·redirect를 사용하지 않는다. 저장소 API 주소 `storage.endpoint`를 dashboard API로 사용하지 않는다. adapter의 Python은 `view.json`의 `python_relative_path`로 기존 mise shim을 사용한다. GUI가 물려준 시스템 Python 3.9에는 설정 로드에 필요한 `tomllib`이 없어 조회가 실패하므로 로그인 셸의 PATH에 의존하지 않는다.

새 bar에는 socket 옆 `*.vibe-subagents-<socket-inode>-<pane-id>.json` 파일을 `0600`·덮어쓰기 금지로 만든다. 파일에는 대상 TUI와 부모 pane·terminal·PID·부모 프로세스 시작 시각·공식 session 참조를 고정하며 토큰·요청 원문을 넣지 않는다. TUI는 본인 pane·프로세스에 해당하는 파일만 읽고, socket 세대나 어느 식별자라도 바뀌면 연결을 거부한다. 정상적인 q/Esc 종료 시 본인이 읽은 파일을 지운다. 강제 종료 뒤 파일이 남아도 다른 TUI PID나 새 socket에는 재사용하지 않는다. 남은 파일을 자동 청소하거나 다른 TUI에 배포하지 않는다.

공식 session이 없으면 `서브 부모 대화 미연결`, API 오류·읽기 실패이면 `서브 조회 실패`, scope가 달라지면 `서브 연결 불일치`로 구분한다. 기존 scope에 과거 대화 참조가 있어도 현재 부모 참조가 없으면, pane·terminal·socket 검증 뒤 `서브 부모 대화 미연결`로 표시한다. 현재 참조가 존재하면서 scope와 다른 경우에는 연결 불일치를 유지한다. 정확한 전체 부모 ID를 받는 `/api/subagents.json?session_id=…&internal=1`의 scope와 개별 항목을 대조하며, 실패 시 전역 조회나 과거 HUD 원장으로 돌아가지 않는다. 부모 CLI의 계보·PID·시작 시각과 TUI terminal·socket을 조회 전후 다시 확인한다. 연결 뒤 다른 대화로 자동 재결합하지 않는다. 공식 session 참조가 나중에 생겼거나 실행 프로세스가 바뀌었다면 명시적으로 다시 열어야 한다. 새 pane의 TUI 프로세스가 아직 준비되지 않았을 때도 scope 설치를 중단하며 자동 재시도하지 않는다.

현재 목록을 보려면 대시보드의 기기별 설정에서도 `[native_subagents] enabled = true`가 필요하다. 설정 반영 후 해당 부모 범위 API가 `kind: codex-app-server`, `parent_loaded: true`, `complete: true`를 반환하는지 확인한다. API 조회 성공과 Herdr의 pane↔대화 연결은 별개다. plain `codex` 또는 공유 daemon에서 공식 SessionStart가 정확한 소유권을 입증하지 못하면 부모 연결은 보류된다. 현재 지원 경로에는 실행 중 대화를 임의로 재연결하는 명령이 없으므로, active/cwd 일치만으로 대화를 보고하거나 scope를 직접 고치지 않는다.

현재 관측은 공식 Codex app-server에서 loaded 부모의 직접 자식을 전부 조회한 응답을 사용한다. `kind=codex-app-server`, `complete=true`, `parent_loaded=true`와 coverage를 확인하고 실제 조회 시각 `observed_at`으로 신선도를 판정한다. native `active`만 실행 관측, `idle`은 유휴, `notLoaded`는 미적재로 표시하며 완료로 추정하지 않는다. 이 완전한 현재 관측에서만 `서브 실행 0`을 확정한다. 과거 lifecycle 목록이 비어 있는 것은 `서브 현재 관측 없음`으로 표시한다. 마지막 lifecycle 이벤트가 오래됐다는 이유만으로 장기 실행 목록을 숨기지 않는다.

표시는 `서브 실행 관측 N · 역할#짧은ID` 한 줄이다. 공식 이름이 있으면 우선하고, 그렇지 않으면 역할과 ID 뒤 8자를 사용해 같은 UUID 앞부분을 가진 담당도 구별한다. 작업 설명의 FIFO 연결로 이름을 추정하거나 요청 본문을 표시하지 않는다. HTTP 2초·adapter 3초 상한과 관측 TTL은 `view.json`에 둔다. scoped receipt `*.observation.json`은 단계·예외 종류·Python 실행 정보만 `0600`으로 기록하며 응답 본문·프롬프트·토큰은 기록하지 않는다. 정상적인 q/Esc 종료 시 본인 receipt도 지운다.

compact 화면에는 남는 높이가 있을 때만 알림 바로 위에 한 줄을 추가한다. 기존 알림과 지표·시각을 우선 보존하며 pane 높이·분할 비율을 늘리지 않는다. 위치·색·최대표시 수·TTL은 `herdr/runtime/view.json`의 `subagents`에 둔다. 이 정보는 TUI에서만 사용하며 전역 status metadata로 보내지 않는다.

2026-11-11 개인 대화는 해당 thread가 출력한 일회성 commentary 표식과 실제 pane 출력·PID·시작 시각·계보를 대조해 연결했다. 업무 대화는 사용자의 명시 지정 매핑과 기존 peer의 확정 쌍·현재 PID/계보·동일 공식 daemon의 정확한 loaded 참조를 대조한 연결이다. 업무 표식을 직접 관측했다는 뜻은 아니다. 두 부모 모두 다른 공식 참조가 없음을 확인한 뒤 정상 `pane.report_agent_session`을 사용했으며 가짜 SessionStart나 현재 Codex 재시작은 하지 않았다.

2026-11-14 default/wA:t1 복구에서는 현재 공식 대화의 지시문·실제 p1 출력·session_meta·부모 PID16964를 대조하고, 과거 대화/PID79776이 남은 scope를 공식 `ensure --relaunch`로 교체했다. 새 하단 pN은 외곽 5행과 기존 작업 분할을 유지한다. 등록된 dashboard 훅이 Python 진입점으로 바뀐 것을 반영해 producer 탐색은 기존 `.sh`와 `.py`의 정확한 파일명을 함께 인식한다. 이 adapter는 기존 심링크로 반영되며 바이너리 빌드는 필요하지 않다.

재연결 성공과 서브 조회 성공은 별개다. 이번 실제 8120 API는 부모 ID를 지정해도 scope/observation 없이 다른 대화의 과거 항목을 반환했고, 기존 Observer의 현재 공식 제어 소켓 조회는 `native_parent_not_loaded`, 이전 소켓은 `native_transport_unavailable`였다. 따라서 현재 관측 성공·서브 0개로 보고하지 않으며 하단은 조회 실패를 유지한다. 메인·다른 작업 pane은 재시작하지 않았다. 다음 조치는 실제 부모가 loaded 상태인 공식 관측 경로를 확인한 뒤 대시보드의 기존 scoped API·native_subagents 설정을 그 경로에 반영하는 것이다. 기존 서비스는 시작 시 설정을 읽으므로 파일·Git 갱신과 실행 중 반영을 구분한다.

현재 두 하단에서 실제 관측을 확인했다. 개인은 `서브 실행 관측 1 · worker#e09c9b9c`, 업무는 `서브 실행 0 · 유휴 3 · 미적재 17`을 표시했다. 외곽 5행·Dock 독립 수집·부모 Codex 프로세스는 보존했다. 기존 실행파일·adapter 심링크로 필요한 release 빌드와 해당 bar 재실행만 반영했으며 테스트·린트·전체 설치·전체 회귀 검사는 수행하지 않았다.
