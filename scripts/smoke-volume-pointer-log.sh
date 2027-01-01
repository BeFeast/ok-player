#!/usr/bin/env bash

# Return the last complete geometry record at or after marker. A read that
# reaches EOF before a newline fails, so a record still being written is skipped.
last_line() {
  local phase="$1" marker="$2" log="$3" line latest=""
  local number='-?[0-9]+([.][0-9]+)?'
  local record="^interaction: volume-pointer phase=$phase pointer=$number thumb-center=$number fill-end=$number level=$number track-width=[0-9]+$"

  while IFS= read -r line; do
    if [[ "$line" =~ $record ]]; then
      latest="$line"
    fi
  done < <(tail -n +"$marker" "$log")

  printf '%s' "$latest"
}
