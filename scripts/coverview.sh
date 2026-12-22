#!/bin/sh
# Turns the report of scripts/coverage.sh into pages for a browser, target/coverage/site*/index.html, with Coverview
# (https://github.com/antmicro/coverview, Apache 2.0). It is built in Docker.
set -eu
cd "$(dirname "$0")/.."
version=9d2148dd525d9ad3cce62c9363fea219a541e963
source="$PWD/target/coverview/$version"
if [ ! -f "$source/dist/index.html" ]; then
    rm -rf "$source"
    mkdir -p "$source"
    git init -q "$source"
    git -C "$source" fetch -q --depth 1 https://github.com/antmicro/coverview.git "$version"
    git -C "$source" checkout -q FETCH_HEAD
    # shellcheck disable=SC2086
    docker run --rm --user "$(id -u):$(id -g)" -e HOME=/tmp -v "$source:/work" -w /work ${DOCKER_ARGS:-} node:22 \
        sh -c 'npm ci --ignore-scripts --no-audit --no-fund && npm run build'
fi

# embed.py changes dist/, so every page is made in a copy. It says nothing when the place for the data is missing.
grep -q 'let originalFiles = {}' "$source/dist/index.html"
for report in full patch; do
    [ -d "target/coverage/$report" ] || continue
    data="$PWD/target/coverage/$report"
    site="$PWD/target/coverage/site-$report"
    mkdir -p "$site"
    cp -R "$source/dist" "$source/embed.py" "$site/"
    (cd "$site" && python3 embed.py --inject-data "$data")
    mv "$site/dist/index.html" "$site/index.html"
    rm -rf "$site/dist" "$site/embed.py"
    echo "$site/index.html"
done
