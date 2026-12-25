set -eu
from=$1
root=/var/lib/postgresql; old=$root/$from/docker; was=$root/$from/was

# The new version refuses to start next to another version's files in a folder named docker.
if [ -d "$old" ]; then
    rm -rf "${was:?}"
    mv "$old" "$was"
fi
if [ -d "$root/archive" ]; then
    mkdir -p "$was"
    rm -rf "${was:?}/archive"
    mv "$root/archive" "$was/archive"
fi
mkdir -p "$root/$from"
touch "$root/$from"
sync
