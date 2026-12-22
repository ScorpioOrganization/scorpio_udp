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
endif()

ament_package()
