#!/bin/sh
set -eu
test "$(id -u)" = 0
test "$(color)" = 'my favorite color is green'
printf '%s\n' "$MESSAGE" > /feature-message
