cmake_minimum_required(VERSION 3.18)
project(scorpio_udp_ffi LANGUAGES C)

find_package(ament_cmake REQUIRED)
include(cmake/find_cargo.cmake)

get_filename_component(workspace "${CMAKE_CURRENT_SOURCE_DIR}/../.." REALPATH)
scorpio_udp_find_cargo("${workspace}/Cargo.toml")

# Optimised unless Debug is asked for: colcon sets no build type by default.
if(CMAKE_BUILD_TYPE STREQUAL "Debug")
  set(profile_dir debug)
  set(profile_args)
else()
  set(profile_dir release)
  set(profile_args --release)
endif()

# Dependencies come from vendor/, so that no network and no crates in the home directory are needed.
set(source_args
  --config "source.crates-io.replace-with='vendored-sources'"
  --config "source.vendored-sources.directory='${workspace}/vendor'")

set(cargo_target_dir "${CMAKE_CURRENT_BINARY_DIR}/cargo")
# The target is named so that CARGO_BUILD_TARGET or a cargo config cannot move the output.
scorpio_udp_host_triple("${SCORPIO_UDP_RUSTC}" triple)
set(library "${cargo_target_dir}/${triple}/${profile_dir}/libscorpio_udp_ffi.a")

# Always runs: cargo knows better than CMake what is out of date.
add_custom_target(cargo_build ALL
  COMMAND ${CMAKE_COMMAND} -E env "RUSTC=${SCORPIO_UDP_RUSTC}"
    "${SCORPIO_UDP_CARGO}" build --quiet --package scorpio_udp_ffi --offline --locked
    --target ${triple}
    --target-dir "${cargo_target_dir}" ${profile_args} ${source_args}
  WORKING_DIRECTORY "${workspace}"
  BYPRODUCTS "${library}"
  VERBATIM)

install(FILES "${library}" DESTINATION lib)
install(DIRECTORY include/ DESTINATION include/${PROJECT_NAME})

ament_package(CONFIG_EXTRAS cmake/scorpio_udp_ffi-extras.cmake)
