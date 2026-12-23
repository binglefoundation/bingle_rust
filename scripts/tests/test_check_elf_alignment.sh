#!/usr/bin/env bash
# Tests for scripts/check_elf_alignment.sh (issue #735). Offline, and with no NDK: a stub readelf
# prints each fixture "library", which holds program header lines as llvm-readelf -lW prints them.
set -uo pipefail

TESTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$TESTS_DIR/../.." && pwd)"
CHECK="$REPO_ROOT/scripts/check_elf_alignment.sh"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

passes=0 fails=0
check() { # <name> <expected> <actual>
  if [[ "$2" == "$3" ]]; then
    passes=$((passes + 1)); echo "  ok   $1"
  else
    fails=$((fails + 1)); echo "  FAIL $1: expected '$2', got '$3'"
  fi
}
verdict() { if READELF="$WORK/readelf" bash "$CHECK" "$@" >/dev/null 2>&1; then echo pass; else echo fail; fi; }

# the stub fails for a library holding "unreadable", as readelf does for a file that isn't ELF.
cat > "$WORK/readelf" <<'STUB'
#!/usr/bin/env bash
if grep -q unreadable "$2"; then exit 1; fi
cat "$2"
STUB
chmod +x "$WORK/readelf"

library() { # <path> <LOAD alignment>...
  local path="$WORK/$1" alignment; shift
  mkdir -p "$(dirname "$path")"
  echo "  PHDR           0x000040 0x0000000000000040 0x0000000000000040 0x000230 0x000230 R   0x8" > "$path"
  for alignment in "$@"; do
    echo "  LOAD           0x000000 0x0000000000000000 0x0000000000000000 0x0005bc 0x0005bc R E $alignment" >> "$path"
  done
}

library good/arm64-v8a/lib.so 0x4000 0x4000
library good/x86_64/lib.so 0x10000
library small/lib.so 0x1000 0x1000
library mixed/lib.so 0x4000 0x1000
library one_bad/arm64-v8a/lib.so 0x4000
library one_bad/x86_64/lib.so 0x1000
library no_load/lib.so
mkdir -p "$WORK/empty" "$WORK/unreadable"
echo unreadable > "$WORK/unreadable/lib.so"

check "16 KB and 64 KB segments pass" pass "$(verdict "$WORK/good")"
check "a single library can be named" pass "$(verdict "$WORK/good/x86_64/lib.so")"
check "4 KB segments fail" fail "$(verdict "$WORK/small")"
check "one 4 KB segment among 16 KB ones fails" fail "$(verdict "$WORK/mixed")"
check "one bad library among good ones fails" fail "$(verdict "$WORK/one_bad")"
check "a bad path after a good one fails" fail "$(verdict "$WORK/good" "$WORK/small")"
check "a library with no LOAD segments fails" fail "$(verdict "$WORK/no_load")"
check "an unreadable library fails" fail "$(verdict "$WORK/unreadable")"
check "a directory with no libraries fails" fail "$(verdict "$WORK/empty")"
check "a missing path fails" fail "$(verdict "$WORK/good" "$WORK/missing")"
check "the report names the library" 1 "$(READELF="$WORK/readelf" bash "$CHECK" "$WORK/one_bad" 2>&1 | grep -c 'one_bad/x86_64/lib.so has a LOAD segment aligned to 0x1000')"

echo "$passes passed, $fails failed"
[[ $fails -eq 0 ]]
