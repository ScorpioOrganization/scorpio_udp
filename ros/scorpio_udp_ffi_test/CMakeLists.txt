cmake_minimum_required(VERSION 3.16)
project(scorpio_udp_ffi_test LANGUAGES C CXX)

find_package(ament_cmake REQUIRED)
find_package(scorpio_udp_ffi REQUIRED)

if(BUILD_TESTING)
  find_package(ament_cmake_gtest REQUIRED)

  # A shared library in between, because ROS components are shared libraries.
  add_library(${PROJECT_NAME}_shared SHARED test/through_shared.c)
  target_link_libraries(${PROJECT_NAME}_shared PRIVATE scorpio_udp_ffi::scorpio_udp_ffi)

  ament_add_gtest(test_link test/test_link.cpp)
  target_link_libraries(test_link ${PROJECT_NAME}_shared scorpio_udp_ffi::scorpio_udp_ffi)
  target_compile_definitions(test_link PRIVATE EXPECTED_VERSION="${scorpio_udp_ffi_VERSION}")

  # What the interface does. The sanitizers find wrong use of memory, also of that from Rust, and leaks.
  set(sanitizers -fsanitize=address,undefined -fno-sanitize-recover=undefined)
  ament_add_gtest(test_delivery test/test_delivery.cpp TIMEOUT 180)
  ament_add_gtest(test_connections test/test_connections.cpp TIMEOUT 180)
  ament_add_gtest(test_wrapper test/test_wrapper.cpp test/c_echo.c TIMEOUT 180)
  foreach(name test_delivery test_connections test_wrapper)
    target_compile_features(${name} PRIVATE cxx_std_17 c_std_11)
    target_compile_options(${name} PRIVATE -Wall -Wextra -Wpedantic -Wshadow -g ${sanitizers})
    target_link_options(${name} PRIVATE ${sanitizers})
    target_link_libraries(${name} scorpio_udp_ffi::scorpio_udp_ffi)
  endforeach()
endif()

ament_package()
