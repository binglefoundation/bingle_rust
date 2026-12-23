#!/usr/bin/env bash
# Guard for Android's 16 KB memory pages (issue #735): fail when a native library has an ELF
# (Executable and Linkable Format) LOAD segment aligned below 16 KB. Such a library doesn't load on
# a device running with 16 KB pages, and Google Play refuses app updates that carry one.
#
# READELF names the readelf to use; build_android.sh passes the NDK's llvm-readelf. The default is
# the readelf on PATH.
#
# Usage (standalone):
#   bash check_elf_alignment.sh <file-or-dir> [more...]
# Usage (sourced):
#   source check_elf_alignment.sh; check_elf_alignment <file-or-dir> [more...]
set -euo pipefail

# Check a single library. Returns 1 and prints a report when a LOAD segment is under-aligned, or
# when the segments can't be read: an unreadable library must not pass.
# $1 = library, $2 = readelf command.
_check_one_elf() {
  local lib="$1" readelf="$2" required=16384 headers alignments alignment
  if ! headers="$("$readelf" -lW "$lib")"; then
    echo "ALIGNMENT: cannot read the program headers of $lib" >&2
    return 1
  fi
  # the alignment is the last column of each LOAD line.
  alignments="$(awk '$1 == "LOAD" { print $NF }' <<<"$headers" | sort -u)"
  if [[ -z "$alignments" ]]; then
    echo "ALIGNMENT: no LOAD segments found in $lib" >&2
    return 1
  fi
  for alignment in $alignments; do
    if [[ ! "$alignment" =~ ^0x[0-9a-fA-F]+$ ]] || (( alignment < required )); then
      echo "ALIGNMENT: $lib has a LOAD segment aligned to $alignment, below 16 KB (0x4000)" >&2
      return 1
    fi
  done
}

# Public: check every .so under the given files or directories. Finding none is a failure.
check_elf_alignment() {
  local readelf="${READELF:-readelf}" target lib checked=0 failed=0
  for target in "$@"; do
    if [[ ! -e "$target" ]]; then
      echo "ALIGNMENT: $target does not exist" >&2
      failed=1
      continue
    fi
    while IFS= read -r -d '' lib; do
      checked=$((checked + 1))
      _check_one_elf "$lib" "$readelf" || failed=1
    done < <(find "$target" -type f -name '*.so' -print0)
  done

  if [[ "$checked" -eq 0 ]]; then
    echo "ALIGNMENT: no .so files to check" >&2
    failed=1
  fi
  if [[ "$failed" -ne 0 ]]; then
    echo "16 KB alignment check FAILED — see above." >&2
    return 1
  fi
  echo "16 KB alignment check passed: $checked native libraries."
}

# Run directly when executed, act as a library when sourced.
if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  case "${1:-}" in
    -h|--help|"") sed -n '2,12p' "${BASH_SOURCE[0]}" ;;
    *)            check_elf_alignment "$@" ;;
  esac
fi
