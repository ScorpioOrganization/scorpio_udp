#!/bin/sh
# Builds and tests the ROS packages with colcon on Humble and Jazzy, without network, on the
# architecture of this machine. Usage: scripts/ros-check.sh [humble|jazzy]...
# With DOCKER_DEFAULT_PLATFORM=linux/arm64 a PC emulates arm64, see docs/maintaining.md.
# The files that git tracks or would add are built, so that nothing ignored can help the build.
set -eu
cd "$(dirname "$0")/.."
[ "$#" -gt 0 ] || set -- humble jazzy
platform="${DOCKER_DEFAULT_PLATFORM:-}"
source_dir="$(mktemp -d)"
trap 'rm -rf "$source_dir"' EXIT
git ls-files -z --cached --others --exclude-standard | tar --null -T - -cf - | tar -xf - -C "$source_dir"
for distro in "$@"; do
    image="scorpio-udp-ros-$distro:$(cksum docker/ros.Dockerfile | cut -d" " -f1)"
    image="$image$(echo "${platform:+-$platform}" | tr / -)"
    docker image inspect "$image" >/dev/null 2>&1 ||
        docker build -t "$image" --build-arg "ROS_DISTRO=$distro" -f docker/ros.Dockerfile docker
    echo "== $distro"
    # The search for leaks does not work in the emulator
    docker run --rm --network none ${platform:+-e ASAN_OPTIONS=detect_leaks=0} \
        -v "$source_dir:/ws/src/scorpio_udp:ro" -w /ws "$image" bash -ec '
      source "/opt/ros/$ROS_DISTRO/setup.bash"
      colcon build --event-handlers console_cohesion+
      colcon test --event-handlers console_cohesion+ --return-code-on-test-failure
      colcon test-result --verbose
    '
done
