#!/bin/sh
# Fake screen helper for the relay tests. It touches no app and no device.
# It logs each call beside itself, with `|` between the arguments. A file named
# after the action replaces the answer: it can set `result`, `line` or `code`,
# or do anything else first.
dir=${0%/*}
(IFS='|'; printf '%s\n' "$*") >> "$dir/calls"
n=0
while read -r _; do n=$((n + 1)); done < "$dir/calls"
window=${2#--window=}
code=0
line=
case $1 in
check) result='{"version":"1.0.0","accessibility":true,"automation":true}' ;;
status) result='{"running":true,"locked":false,"protected_dialog":false}' ;;
open) result="{\"window_id\":$n}" ;;
read) result="{\"window_id\":$window,\"scan_id\":$n,\"dump\":\"{\\\"rows\\\": [1.50]}\"}" ;;
close) result="{\"window_id\":$window,\"scan_id\":$n}" ;;
# Not an action. The tests also use this file in place of `codesign`.
--verify) result=null ;;
*) exit 64 ;;
esac
[ -f "$dir/$1" ] && . "$dir/$1"
[ -n "$line" ] ||
    line="{\"protocol\":\"achan-kakao-helper/v0-draft\",\"action\":\"$1\",\"result\":$result}"
printf '%s\n' "$line"
exit "$code"
