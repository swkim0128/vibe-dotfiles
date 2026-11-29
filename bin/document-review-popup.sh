#!/bin/bash
set -euo pipefail

fail() {
  printf '%s\n다시 열기: bash ~/.config/herdr/document-review-popup.sh --show-popup\n' "$1" >&2
  exit 2
}

vault=${PARA_PATH:-$HOME/Project/para}
action=view
document=${DOCUMENT_REVIEW_FILE:-}
while [[ $# -gt 0 ]]; do
  case "$1" in
    --vault)
      [[ $# -ge 2 ]] || fail '--vault에는 볼트 경로가 필요합니다.'
      vault=$2
      shift 2
      ;;
    --list|--list0)
      action=${1#--}
      shift
      ;;
    --open|--confirm|--preview)
      [[ $# -ge 2 ]] || fail "$1에는 문서 경로가 필요합니다."
      action=${1#--}
      document=$2
      shift 2
      ;;
    --show-popup)
      action=show-popup
      shift
      if [[ $# -gt 0 && "$1" != --* ]]; then
        document=$1
        shift
      fi
      ;;
    --help)
      printf '%s\n' '사용: document-review-popup.sh [--vault 볼트] [--show-popup [문서]|--open 문서|--confirm 문서|--list]' \
        '--show-popup: 기존 Herdr 문서 팝업 열기. --open: 팝업 안에서 지정 문서를 처음 선택.' \
        '--confirm: 사용자가 명시적으로 확인한 문서의 review_required만 false로 저장.' \
        'Ctrl+j/k 목록 이동 · Ctrl+d/u 본문 이동 · Ctrl+y 확인완료 · Esc 닫기'
      exit 0
      ;;
    *) fail "지원하지 않는 인자: $1" ;;
  esac
done

[[ -d "$vault" ]] || fail "볼트가 없습니다: $vault"
vault=$(realpath "$vault")
script=$(realpath "${BASH_SOURCE[0]}")
export PARA_PATH="$vault" DOCUMENT_REVIEW_SCRIPT="$script"

# 첫 frontmatter의 최상위 속성만 읽는다. 본문의 같은 문구는 대상이 아니다.
review_pattern='(?m)\A---\r?\n(?:(?!---[ \t]*\r?$).*\n)*?review_required:[ \t]*true[ \t]*(?:#[^\r\n]*)?\r?\n(?:(?!---[ \t]*\r?$).*\n)*?---[ \t]*\r?(?:\n|\z)'

validate_document() {
  [[ -f "$document" && "$document" == *.md ]] || fail "Markdown 문서가 없습니다: $document"
  document=$(realpath "$document")
  [[ "$document" == "$vault/"* ]] || fail '지정한 문서가 대상 볼트 밖에 있습니다.'
  rg --pcre2 --multiline --quiet "$review_pattern" "$document" || fail '확인 필요 frontmatter가 true인 문서만 열거나 확인할 수 있습니다.'
}

list_documents() {
  local path status
  if [[ -n "$document" ]]; then
    printf '%s\0' "$document"
  fi
  while IFS= read -r -d '' path; do
    [[ "$path" == "$document" ]] || printf '%s\0' "$path"
  done < <(
    if rg --pcre2 --multiline --files-with-matches --null --hidden \
      --glob '*.md' --glob '!.git/**' --glob '!.obsidian/**' \
      --glob '!**/work-log/**' --glob '!**/.work-log/**' "$review_pattern" "$vault"; then
      :
    else
      status=$?
      [[ "$status" == 1 ]] || exit "$status"
    fi
  )
}

case "$action" in
  confirm)
    validate_document
    perl - "$document" <<'PERL'
use strict;
use warnings;
use Fcntl qw(:flock SEEK_SET);
open my $file, '+<', $ARGV[0] or die "문서를 열지 못했습니다: $!\n";
flock($file, LOCK_EX) or die "문서를 잠그지 못했습니다: $!\n";
binmode $file;
my $data = do { local $/; <$file> };
$data =~ /\A---\r?\n(.*?)^---[ \t]*\r?(?:\n|\z)/ms or die "frontmatter가 없습니다.\n";
my ($start, $length, $frontmatter) = ($-[1], $+[1] - $-[1], $1);
my @keys = $frontmatter =~ /^review_required:/mg;
@keys == 1 or die "review_required 속성이 정확히 하나여야 합니다.\n";
$frontmatter =~ s/^(review_required:[ \t]*)true([ \t]*(?:\#[^\r\n]*)?\r?)$/${1}false$2/m
  or die "review_required가 true가 아니므로 변경하지 않았습니다.\n";
substr($data, $start, $length, $frontmatter);
seek($file, 0, SEEK_SET) or die "문서 위치 이동 실패: $!\n";
print {$file} $data or die "문서 저장 실패: $!\n";
truncate($file, tell($file)) or die "문서 저장 길이 변경 실패: $!\n";
close $file or die "문서 닫기 실패: $!\n";
PERL
    printf '문서 확인완료: %s\n' "$document"
    exit 0
    ;;
  preview)
    validate_document
    exec glow --pager=false --style dark --width "${FZF_PREVIEW_COLUMNS:-100}" "$document"
    ;;
  show-popup)
    [[ -z "$document" ]] || validate_document
    exec herdr plugin pane open --plugin vibe.top-alert --entrypoint documents \
      --env "PARA_PATH=$vault" --env "DOCUMENT_REVIEW_FILE=$document" --focus
    ;;
  open) validate_document ;;
  view) [[ -z "$document" ]] || validate_document ;;
esac

case "$action" in
  list0) document=; list_documents; exit 0 ;;
  list)
    document=
    while IFS= read -r -d '' path; do printf '%s\n' "$path"; done < <(list_documents)
    exit 0
    ;;
esac

for dependency in rg fzf glow perl; do
  command -v "$dependency" >/dev/null 2>&1 || fail "필요한 기존 도구가 없습니다: $dependency"
done

if fzf --read0 --print0 --no-sort --no-multi --layout=reverse --height=100% \
  --prompt='확인 필요 문서 > ' \
  --header='Ctrl+j/k 목록 · Ctrl+d/u 본문 · Ctrl+y 문서 확인완료 · Esc 닫기' \
  --preview='bash "$DOCUMENT_REVIEW_SCRIPT" --preview {}' --preview-window='right:70%:wrap' \
  --bind='ctrl-j:down,ctrl-k:up,ctrl-d:preview-half-page-down,ctrl-u:preview-half-page-up,esc:abort,enter:ignore' \
  --bind='ctrl-y:execute(bash "$DOCUMENT_REVIEW_SCRIPT" --confirm {})+reload(bash "$DOCUMENT_REVIEW_SCRIPT" --list0)' \
  < <(list_documents) >/dev/null; then
  exit 0
else
  result=$?
  [[ "$result" == 1 || "$result" == 130 ]] && exit 0
  exit "$result"
fi
