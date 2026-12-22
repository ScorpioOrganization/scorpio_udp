# The Rust library as the imported target scorpio_udp_ffi::scorpio_udp_ffi.
if(NOT TARGET scorpio_udp_ffi::scorpio_udp_ffi)
  find_package(Threads REQUIRED)
  get_filename_component(_scorpio_udp_ffi_prefix "${scorpio_udp_ffi_DIR}/../../.." ABSOLUTE)
  add_library(scorpio_udp_ffi::scorpio_udp_ffi STATIC IMPORTED)
  # The system libraries are the ones `rustc --print native-static-libs` names for Linux.
  set_target_properties(scorpio_udp_ffi::scorpio_udp_ffi PROPERTIES
    IMPORTED_LOCATION "${_scorpio_udp_ffi_prefix}/lib/libscorpio_udp_ffi.a"
    INTERFACE_INCLUDE_DIRECTORIES "${_scorpio_udp_ffi_prefix}/include/scorpio_udp_ffi"
    INTERFACE_LINK_LIBRARIES "Threads::Threads;${CMAKE_DL_LIBS};gcc_s;m;rt;util")
  unset(_scorpio_udp_ffi_prefix)
endif()
list(APPEND scorpio_udp_ffi_TARGETS scorpio_udp_ffi::scorpio_udp_ffi)
