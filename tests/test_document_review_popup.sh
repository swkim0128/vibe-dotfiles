#!/bin/bash
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
viewer="$repo/bin/document-review-popup.sh"
fixture=$(mktemp -d "${TMPDIR:-/tmp}/document-review.XXXXXXXX")
trap 'rm -rf "$fixture"' EXIT
vault="$fixture/업무 볼트"
mkdir -p "$vault/문서" "$fixture/bin"
target="$vault/문서/한글 공백.md"
cat >"$target" <<'DOCUMENT'
---
status: in_progress
review_required: true # 사용자 확인 필요
other: "true"
---
# 검토 본문

review_required: true
본문과 status는 보존한다.
DOCUMENT
cat >"$fixture/expected.md" <<'DOCUMENT'
---
status: in_progress
review_required: false # 사용자 확인 필요
other: "true"
---
# 검토 본문

review_required: true
본문과 status는 보존한다.
DOCUMENT
cp "$target" "$fixture/before.md"
cat >"$vault/body-only.md" <<'DOCUMENT'
---
status: todo
---
review_required: true
DOCUMENT
cat >"$vault/no-frontmatter.md" <<'DOCUMENT'
review_required: true
DOCUMENT
cat >"$vault/already-reviewed.md" <<'DOCUMENT'
---
review_required: false
---
DOCUMENT

# SCN-DOC-01: 본문 속성을 제외하고 true frontmatter만 조회하며 열람은 변경하지 않는다.
listed=$(bash "$viewer" --vault "$vault" --list)
[[ "$listed" == "$target" ]]
cmp "$target" "$fixture/before.md"
bash "$viewer" --vault "$vault" --preview "$target" >"$fixture/preview.txt"
rg --quiet '검토 본문' "$fixture/preview.txt"
cmp "$target" "$fixture/before.md"

# SCN-DOC-02: 직접 초기선택과 목록/본문 키는 기존 fzf에 전달한다.
cat >"$fixture/bin/fzf" <<'FZF'
#!/bin/bash
printf '%s\n' "$@" >"$DOCUMENT_REVIEW_TEST_ARGS"
cat >"$DOCUMENT_REVIEW_TEST_INPUT"
exit 130
FZF
chmod +x "$fixture/bin/fzf"
DOCUMENT_REVIEW_TEST_ARGS="$fixture/args" DOCUMENT_REVIEW_TEST_INPUT="$fixture/input" \
  PATH="$fixture/bin:$PATH" bash "$viewer" --vault "$vault" --open "$target"
rg --quiet --fixed-strings 'ctrl-j:down,ctrl-k:up,ctrl-d:preview-half-page-down,ctrl-u:preview-half-page-up,esc:abort,enter:ignore' "$fixture/args"
rg --quiet --fixed-strings 'right:70%:wrap' "$fixture/args"
IFS= read -r -d '' first <"$fixture/input"
[[ "$first" == "$target" ]]
cmp "$target" "$fixture/before.md"

# SCN-DOC-03: 명시 확인은 한 속성만 바꾸고 재조회에서 제외한다.
bash "$viewer" --vault "$vault" --confirm "$target"
cmp "$target" "$fixture/expected.md"
[[ -z "$(DOCUMENT_REVIEW_FILE="$target" bash "$viewer" --vault "$vault" --list)" ]]

# SCN-DOC-04: false·키 없음·볼트 밖·중복 키는 쓰기 전에 거부한다.
cp "$fixture/before.md" "$fixture/outside.md"
cat >"$vault/duplicate.md" <<'DOCUMENT'
---
review_required: true
review_required: false
---
원본 보존
DOCUMENT
for rejected in "$target" "$vault/body-only.md" "$fixture/outside.md" "$vault/duplicate.md"; do
  cp "$rejected" "$fixture/rejected-before.md"
  if bash "$viewer" --vault "$vault" --confirm "$rejected" >"$fixture/rejected-output" 2>&1; then
    printf 'FAIL: 부적격 문서가 확인 처리됨: %s\n' "$rejected" >&2
    exit 1
  fi
  cmp "$rejected" "$fixture/rejected-before.md"
done
printf 'PASS: SCN-DOC-01~04 · frontmatter 조회/직접선택/명시확인/원본보존\n'
