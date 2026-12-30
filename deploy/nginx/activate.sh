#!/usr/bin/env bash
# Receives three private lines on the already authenticated SSH connection.
set -euo pipefail
set +x
umask 077
cd -- "$(dirname -- "$0")"
[[ $# == 1 && $1 =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}$ ]] || exit 2
IFS= read -r pub
IFS= read -r key
IFS= read -r password
password=$(printf '%s' "$password" | tr -d '\r')
[[ $password =~ ^[a-f0-9]{36}$ ]] || exit 2
entry=$(printf '%s\n' "$password" | htpasswd -niB -C 12 operator)
unset password
printf '%s\n%s\n%s\n' "$pub" "$key" "$(printf '%s' "$entry" | cut -d: -f2)" | bash install.sh "$1" 443 printdock
