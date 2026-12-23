#!/bin/sh
exec "$(dirname "$0")/patched.sh" smithay https://github.com/Smithay/smithay ac5991ed2ac4280bf2af99003f21279dc7a9275f "$@"
