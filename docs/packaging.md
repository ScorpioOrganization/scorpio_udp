# Building with ROS 2

`crates/scorpio_udp_ffi` is both a crate and the ROS 2 package of the same name. `colcon build` compiles it with
cargo and installs a static library and its header. It works on Humble and Jazzy, on x86_64 and arm64, without
network.

## What a machine needs

Rust 1.88 or newer. Ubuntu 22.04 and 24.04 have it as packages, also for arm64:

    apt install cargo-1.89 rustc-1.89

The build takes `cargo` and `rustc` from the PATH if they are new enough (rustup), otherwise the newest of these
packages. Another toolchain can be named with both `-DSCORPIO_UDP_CARGO=` and `-DSCORPIO_UDP_RUSTC=`.
A machine without network needs the packages installed beforehand. After removing or replacing a toolchain,
configure again with `colcon build --cmake-force-configure`.

With the colcon extensions `colcon-cargo` or `colcon-ros-cargo` installed, colcon treats the crates as packages of
their own and the build fails. They are not supported.

## Use from a package

`package.xml`:

    <depend>scorpio_udp_ffi</depend>

`CMakeLists.txt`:

    find_package(scorpio_udp_ffi REQUIRED)
    target_link_libraries(my_target scorpio_udp_ffi::scorpio_udp_ffi)

and `#include <scorpio_udp_ffi/scorpio_udp.hpp>` in C++17, or `<scorpio_udp_ffi/scorpio_udp_ffi.h>` in C. How to use them is
in `docs/bindings.md`. `ros/scorpio_udp_ffi_test` is an example.

## Choices

- Static library: nothing to find at run time, and it links into shared libraries such as ROS components.
- Optimised unless `CMAKE_BUILD_TYPE` is `Debug`, because colcon sets no build type by default.
- No corrosion or other CMake helper, which would be one more thing to have on the rover.
- Building on the target machine only. Cross-compiling is not set up.

## Crates without network

`vendor/` holds the crates, among them `vstd`, the library of the proof tool. After a change of `Cargo.lock` run
`scripts/vendor.sh` (needs Docker) and commit the result. CI fails if this is forgotten. Only crates that the library is compiled
from are complete. Cargo also wants the ones used only by tests or other systems, so they are there with empty
code. Tests therefore run with crates from crates.io, as `scripts/check.sh` does.

## Checking

`scripts/ros-check.sh` builds and tests both ROS releases in Docker without network.
