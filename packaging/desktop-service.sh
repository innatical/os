#!/bin/sh
# Writes the desktop's innos.service from the server's. The desktop has no Docker, and /run/innos is shared with the
# initrd, diskd and the GPU setup, so tmpfiles makes it instead of innos, whose restarts would empty it.
set -eu
awk '
    { gsub(/ docker\.service/, "") }
    /^RuntimeDirectory(Mode)?=/ { next }
    /^(Slice|OOMScoreAdjust|OOMPolicy)=/ { next }
    { print }
    /^\[Service\]$/ { print "Type=notify" }
' "$(dirname "$0")/innos.service"
