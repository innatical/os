#!/bin/sh
exec "$(dirname "$0")/patched.sh" base2histogram https://github.com/drmingdrmer/base2histogram 125f07670e1e287ad95e33a4e66b41c959fb59b8 "$@"
