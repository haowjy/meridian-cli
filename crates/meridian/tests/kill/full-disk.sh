#!/bin/sh
# Allocate a disposable bounded volume. Never fill an existing mount.
set -eu
ulimit -c 0
here=$(dirname "$0")
temp=$(mktemp -d)
mountpoint=$temp/fs
mkdir "$mountpoint"
trap 'rm -rf "$temp"' EXIT
case $(uname -s) in
    Linux)
        unshare --user --map-current-user --keep-caps --mount --propagation private sh -ec '
            mount -t tmpfs -o size=6m,mode=700 tmpfs "$1"
            MATRIX_DISK=$1 uv run --no-project python "$2/matrix.py" Matrix.test_log_enospc Matrix.test_journal_enospc
        ' sh "$mountpoint" "$here"
        ;;
    Darwin)
        hdiutil create -quiet -size 16m -fs HFS+ -volname meridian-kill "$temp/disk.dmg"
        hdiutil attach -quiet -nobrowse -mountpoint "$mountpoint" "$temp/disk.dmg"
        trap 'hdiutil detach -quiet "$mountpoint" && rm -rf "$temp"' EXIT
        MATRIX_DISK=$mountpoint uv run --no-project python "$here/matrix.py" Matrix.test_log_enospc Matrix.test_journal_enospc
        ;;
    *) exit 2 ;;
esac
