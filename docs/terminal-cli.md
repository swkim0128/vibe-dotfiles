# vibe-terminal — 정본 이관 안내

`vibe-terminal`(터미널 선택·작업공간·명령 실행 탭) 실행기와 정의 파일·테스트의 정본은 2026-12-08 **vibe-ai-config `scripts/terminal-suite/`** 로 통합됐다. 공개 계약은 vibe-ai-config `docs/terminal-cli.md`를 따른다.

이 저장소에 남는 것:

- `vibe-tools/`의 사용자 데이터 — 프로젝트 목록(`cmux-projects*.txt`·`cmux-ops*.txt`), 선택 파일(`terminal-runtime.json`), 명령 목록(`commands_*.txt`)
- cmux 런처·워커 스크립트

`~/.config/vibe-tools`(= 이 저장소 `vibe-tools/`)에는 vibe-ai-config 설치기가 `vibe-terminal.sh`·`vibe_terminal.py`·`terminal-backends.json` 세 링크를 둔다(`.gitignore` 제외 대상). herdr 키 바인딩(`herdr/config.toml`)·`cmux-lib.sh`·`herdr/hud.py`는 그 경로를 그대로 읽는다. `~/.local/bin/vibe-terminal`도 vibe-ai-config 설치기가 연결한다.
