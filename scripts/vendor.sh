#!/bin/sh
# Writes vendor/, the crates that the ROS build compiles offline. Run it after Cargo.lock changes. Needs network.
#
# Cargo wants every crate of Cargo.lock to be present, also those used only by tests (proptest) or on
# other systems (windows-sys). Their code is replaced by an empty file, which keeps vendor/ small.
# Tests are therefore run without vendor/, with crates from crates.io.
#
# It runs in the Rust image of docker/Dockerfile, because another release of cargo can write other files and CI
# compares them. Extra options for `docker run` can be passed in DOCKER_ARGS.
set -eu
cd "$(dirname "$0")/.."
if [ "${1:-}" != --in-container ]; then
    image="$(sed -n 's/^FROM //p' docker/Dockerfile)"
    # shellcheck disable=SC2086
    exec docker run --rm --user "$(id -u):$(id -g)" -e CARGO_HOME=/tmp/cargo -v "$PWD:/work" -w /work \
        ${DOCKER_ARGS:-} "$image" scripts/vendor.sh --in-container
fi
# Built next to vendor/ and moved over it at the end, so that a failure leaves the old one.
new="$(mktemp -d ./vendor.XXXXXX)"
needed="$(mktemp)"
tree="$(mktemp)"
trap 'rm -rf "$new" "$needed" "$tree"' EXIT
cargo vendor --locked --versioned-dirs "$new" >/dev/null
for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu; do
    cargo tree --locked --package scorpio_udp_ffi --edges normal,build --prefix none --target "$target" \
        --format '{p}' >"$tree"
    # Not a pipe from cargo: its failure would be lost and every crate would be emptied.
    awk '{ sub(/^v/, "", $2); print $1 "-" $2 }' "$tree" >>"$needed"
done
for dir in "$new"/*/; do
    name="$(basename "$dir")"
    grep -qxF "$name" "$needed" && continue
    python3 - "$dir" <<'PY'
import hashlib, json, os, shutil, sys, tomllib

root = sys.argv[1]
with open(os.path.join(root, "Cargo.toml"), "rb") as f:
    manifest = tomllib.load(f)
with open(os.path.join(root, ".cargo-checksum.json")) as f:
    package = json.load(f)["package"]

# Cargo reads the manifest of an unused crate, but never compiles it. It only wants its targets to exist.
targets = [manifest.get("lib", {}).get("path", "src/lib.rs")]
for kind in ("bin", "example", "test", "bench"):
    targets += [t["path"] for t in manifest.get(kind, []) if "path" in t]
build = manifest.get("package", {}).get("build")
if isinstance(build, str):
    targets.append(build)

for entry in os.listdir(root):
    if entry == "Cargo.toml" or entry.upper().startswith(("LICENSE", "COPYING")):
        continue
    path = os.path.join(root, entry)
    shutil.rmtree(path) if os.path.isdir(path) else os.remove(path)

files = {}
for target in ["Cargo.toml"] + targets:
    path = os.path.join(root, os.path.normpath(target))
    if target != "Cargo.toml":
        os.makedirs(os.path.dirname(path), exist_ok=True)
        open(path, "w").close()
    with open(path, "rb") as f:
        files[os.path.normpath(target)] = hashlib.sha256(f.read()).hexdigest()
with open(os.path.join(root, ".cargo-checksum.json"), "w") as f:
    json.dump({"files": files, "package": package}, f, sort_keys=True)
PY
done
# mktemp and some crate files are not readable by others.
chmod -R u=rwX,go=rX "$new"
rm -rf vendor
mv "$new" vendor
du -sh vendor
