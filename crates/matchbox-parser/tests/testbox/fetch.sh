#!/bin/sh
# Downloads the TestBox commit named in VERSION (about 2 MB) into target/testbox/<commit>, which git
# ignores, and prints the directory. Does nothing when the directory is already there.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
sha=$(tr -d '[:space:]' < "$here/VERSION")
dest="$here/../../../../target/testbox/$sha"
if [ ! -d "$dest" ]; then
    rm -rf "$dest.tmp"
    mkdir -p "$dest.tmp"
    curl -fsSL "https://github.com/Ortus-Solutions/testbox/archive/$sha.tar.gz" | tar -xz -C "$dest.tmp" --strip-components=1
    mv "$dest.tmp" "$dest"
fi
echo "$dest"
