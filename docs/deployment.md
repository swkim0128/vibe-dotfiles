# `vibe-dotfiles` 배포 및 실행 구성 가이드 (How-to)

> 시스템 구조는 [`docs/architecture-map.html`](architecture-map.html), 인터페이스·경로 사전은 [`docs/interfaces.md`](interfaces.md), 장애 대응은 [`docs/runbook.md`](runbook.md)를 참조합니다.

---

## 1. 설치 진입점과 프로필 정책

이 저장소는 개인 기기와 업무 기기에 **동일한 전체 설정**을 배포합니다. `work`·`personal` 인자는 머신 식별 호환용이며 `manifests/common.conf`의 단계·패키지·링크를 다르게 덮어쓰지 않습니다.

| 항목 | 경로 / 명령 | 설명 |
| --- | --- | --- |
| 설치 진입점 | `./install.sh [work\|personal] [--dry-run]` | 전체 22개 단계 실행 또는 변경 없는 드라이런 |
| 머신 프로필 저장 | `~/.config/vibe-dotfiles/profile` | 최초 설치 시 기록되며 이후 다른 프로필 실행을 방지 |
| 프로필 강제 전환 | `VIBE_PROFILE_SWITCH=1 ./install.sh <mode>` | 저장된 프로필을 변경해야 할 때만 사용 |
| 역방향 백업 | `./backup.sh` | 현재 시스템 dotfiles를 저장소로 복사 (이미 심링크된 항목은 skip) |

---

## 2. macOS 신규 · 기존 기기 설치 절차

### 2.1 설치 대상 사전 확인 (쓰기·다운로드 없음)

```bash
cd ~/Project/vibe-dotfiles
./install.sh work --dry-run
```

### 2.2 전체 설치 실행

```bash
cd ~/Project/vibe-dotfiles
./install.sh personal   # 업무 기기는 ./install.sh work
```

기존 파일이나 다른 대상을 가리키는 심볼릭 링크가 있으면 `safe_link`가 `<경로>.bak.<YYYYMMDD_HHMMSS>`로 백업한 뒤 새 심볼릭 링크를 생성합니다.

### 2.3 설치 직후 셸·외부 앱 반영

```bash
source ~/.zshrc
```

- **Neovim 최초 실행 전**: NvChad 스타터가 없는 신규 Mac은 아래를 1회 실행합니다.
  ```bash
  git clone https://github.com/NvChad/starter ~/.config/nvim && nvim
  ```
- **Hammerspoon**: 앱을 실행한 뒤 메뉴 막대에서 **Reload Config**를 선택합니다.
- **cmux**: `socketControlMode=full` 적용을 위해 cmux 앱을 1회 재시작합니다.
- **외부 AI 하네스(선택)**: 별도 저장소(`vibe-ai-config`)를 사용하는 경우 독립 실행합니다.
  ```bash
  ~/Project/vibe-ai-config/install.sh work   # 또는 personal
  ```

---

## 3. Herdr Rust 실행기 빌드 및 설정 리로드

`install.sh`의 `herdr_config` 단계가 아래 절차를 자동 수행하지만, Rust 코드(`herdr/runtime/`)나 설정(`herdr/config.toml`, `bar.json`, `view.json`)만 갱신했을 때는 단독 실행할 수 있습니다.

### 3.1 `vibe-herdr` 릴리즈 빌드

```bash
cd ~/Project/vibe-dotfiles
mise exec -- cargo build --locked --release --manifest-path herdr/runtime/Cargo.toml
```

산출물은 `herdr/runtime/target/release/vibe-herdr`에 생성되며 `~/.config/herdr/vibe-herdr` 심볼릭 링크가 이를 가리킵니다.

### 3.2 실행 중인 Herdr 탭에서 플러그인 연결 · 리로드 · 하단 TUI 배치

반드시 **Herdr 내부의 실행 셸**(`HERDR_SOCKET_PATH`, `HERDR_TAB_ID`가 설정된 세션)에서 순서대로 실행합니다.

```bash
herdr plugin link "$HOME/Project/vibe-dotfiles/herdr/plugins/top-alert"
herdr server reload-config
~/.config/herdr/vibe-herdr bar ensure --current
```

> **참고**: `herdr/patches/`의 Herdr 본체 패치(`status-height.patch` 등)는 `install.sh`가 자동 적용하지 않습니다. 본체 높이나 복사 동작 패치가 필요하면 [`herdr/patches/README.md`](../herdr/patches/README.md)를 따라 별도 빌드·배포합니다.

---

## 4. `Brewfile` 패키지 설치 및 예외 처리

| 상황 | 동작 / 조치 명령 |
| --- | --- |
| 전체 패키지 설치 (멱등) | `brew bundle --file Brewfile` |
| 미설치 항목만 점검 | `brew bundle check --file Brewfile` |
| 수동 설치된 `.app` 공존 | `Brewfile`의 `manual_app?` 가드가 `/Applications`·`~/Applications`에 수동 설치된 앱(`drawio`, `rancher`, `codexbar`, `ghostty`, `cmux`, `hammerspoon`, `thaw`)의 adopt 충돌을 자동 건너뜀 |
| 비관리자(sudo 불가) 계정 | `user_appdir?` 가드가 `hammerspoon`·`thaw`를 `~/Applications`에 설치. 그 외 `/Applications` 쓰기가 필요한 신규 cask는 수동 설치 |
| macOS 버전 제약 (예: `thaw`는 macOS 26 이상 필요) | `brew_packages` 단계가 실패하면 `brew bundle`에서 해당 항목만 제외해 설치하거나, 아래 개별 단계 재실행으로 `brew_packages`를 건너뜀 |

### `brew_packages`만 건너뛰고 나머지 설치 단계 실행하기

`install.sh`는 `set -euo pipefail`로 동작하므로 `brew bundle`이 macOS 버전 제약 등으로 실패하면 후속 단계가 중단됩니다. 이때 `lib/install-steps.sh`의 단계 함수를 직접 호출해 나머지 설정만 반영할 수 있습니다.

```bash
bash -c '
  set -euo pipefail
  DOTFILES="$HOME/Project/vibe-dotfiles"
  MODE="$(cat "$HOME/.config/vibe-dotfiles/profile" 2>/dev/null || echo personal)"
  source "$DOTFILES/manifests/common.conf"
  source "$DOTFILES/profiles/$MODE.conf"
  source "$DOTFILES/lib/install-steps.sh"
  for step in "${INSTALL_STEPS[@]}"; do
    [[ "$step" == "brew_packages" ]] && continue
    "install_$step"
  done
'
```

---

## 5. 설정 반영 검증 명령

변경 후 아래 단일 명령으로 각 계층의 정합성을 확인합니다.

```bash
# 1. 설치기 드라이런 (선언·단계 정합성 확인)
./install.sh work --dry-run

# 2. Homebrew 패키지 충족 여부
brew bundle check --file Brewfile

# 3. Herdr 설정·JSON·바이너리 점검
~/.config/herdr/vibe-herdr config-check

# 4. 셸 스크립트 문법 검증
shellcheck install.sh
shellcheck lib/install-steps.sh

# 5. tmux 설정 격리 검증 (현재 세션 무영향)
tmux -L verifytest -f tmux/.tmux.conf new-session -d -s verify
tmux -L verifytest kill-server

# 6. cmux 내부에서 Codex 바이너리 실경로 확인 (shim 오판 방지)
/opt/homebrew/bin/codex --version
```
