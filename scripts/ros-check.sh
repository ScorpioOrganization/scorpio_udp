#!/bin/sh
# Builds and tests the ROS packages with colcon on Humble and Jazzy, without network, on the
# architecture of this machine. Usage: scripts/ros-check.sh [humble|jazzy]...
# The files that git tracks or would add are built, so that nothing ignored can help the build.
set -eu
cd "$(dirname "$0")/.."
[ "$#" -gt 0 ] || set -- humble jazzy
source_dir="$(mktemp -d)"
trap 'rm -rf "$source_dir"' EXIT
git ls-files -z --cached --others --exclude-standard | tar --null -T - -cf - | tar -xf - -C "$source_dir"
for distro in "$@"; do
    image="scorpio-udp-ros-$distro:$(cksum docker/ros.Dockerfile | cut -d" " -f1)"
    docker image inspect "$image" >/dev/null 2>&1 ||
        docker build -t "$image" --build-arg "ROS_DISTRO=$distro" -f docker/ros.Dockerfile docker
    echo "== $distro"
    docker run --rm --network none -v "$source_dir:/ws/src/scorpio_udp:ro" -w /ws "$image" bash -ec '
      source "/opt/ros/$ROS_DISTRO/setup.bash"
      colcon build --event-handlers console_cohesion+
      colcon test --event-handlers console_cohesion+ --return-code-on-test-failure
      colcon test-result --verbose
    '
done
