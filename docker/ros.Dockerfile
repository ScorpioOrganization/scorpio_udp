# A ROS 2 machine with the Rust of Ubuntu, like the rover: no rustup, no crates, no Verus.
ARG ROS_DISTRO=humble
FROM ros:${ROS_DISTRO}-ros-base

RUN apt-get update \
    && apt-get install -y --no-install-recommends cargo-1.89 rustc-1.89 \
    && rm -rf /var/lib/apt/lists/*
