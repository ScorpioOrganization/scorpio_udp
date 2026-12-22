# Sets SCORPIO_UDP_CARGO and SCORPIO_UDP_RUSTC to a toolchain that is new enough.
# Both can be given with -D. Otherwise `cargo` and `rustc` on the PATH are tried first (rustup),
# then the versioned Ubuntu packages, newest first (cargo-1.91 with rustc-1.91).

# Sets `result` to the target triple that `rustc` compiles for by default.
function(scorpio_udp_host_triple rustc result)
  execute_process(COMMAND "${rustc}" -vV OUTPUT_VARIABLE output RESULT_VARIABLE status ERROR_QUIET)
  if(NOT status EQUAL 0 OR NOT output MATCHES "\nhost: ([^\n]+)")
    message(FATAL_ERROR "Cannot ask ${rustc} for its target.")
  endif()
  set(${result} "${CMAKE_MATCH_1}" PARENT_SCOPE)
endfunction()

function(scorpio_udp_rustc_is_new_enough rustc minimum result)
  execute_process(COMMAND "${rustc}" --version
    OUTPUT_VARIABLE output RESULT_VARIABLE status ERROR_QUIET)
  set(${result} FALSE PARENT_SCOPE)
  if(status EQUAL 0 AND output MATCHES "^rustc ([0-9]+\\.[0-9]+\\.[0-9]+)")
    if(NOT CMAKE_MATCH_1 VERSION_LESS minimum)
      set(${result} TRUE PARENT_SCOPE)
    endif()
  endif()
endfunction()

function(scorpio_udp_find_cargo workspace_manifest)
  file(STRINGS "${workspace_manifest}" line REGEX "^rust-version *=")
  string(REGEX MATCH "[0-9]+\\.[0-9]+(\\.[0-9]+)?" minimum "${line}")

  if(SCORPIO_UDP_CARGO OR SCORPIO_UDP_RUSTC)
    scorpio_udp_rustc_is_new_enough("${SCORPIO_UDP_RUSTC}" "${minimum}" usable)
    if(NOT SCORPIO_UDP_CARGO OR NOT usable)
      message(FATAL_ERROR "Give both SCORPIO_UDP_CARGO and SCORPIO_UDP_RUSTC, rustc ${minimum} or newer.")
    endif()
    return()
  endif()

  set(suffixes "")
  file(GLOB versioned /usr/bin/cargo-1.*)
  foreach(path IN LISTS versioned)
    if(path MATCHES "/cargo-(1\\.[0-9]+)$")
      list(APPEND suffixes "${CMAKE_MATCH_1}")
    endif()
  endforeach()
  # Newest first.
  list(SORT suffixes COMPARE NATURAL ORDER DESCENDING)

  foreach(suffix IN ITEMS path ${suffixes})
    if(suffix STREQUAL "path")
      find_program(cargo_candidate_path cargo)
      find_program(rustc_candidate_path rustc)
      set(cargo "${cargo_candidate_path}")
      set(rustc "${rustc_candidate_path}")
    else()
      set(cargo "/usr/bin/cargo-${suffix}")
      set(rustc "/usr/bin/rustc-${suffix}")
    endif()
    if(cargo AND rustc)
      scorpio_udp_rustc_is_new_enough("${rustc}" "${minimum}" usable)
      if(usable)
        message(STATUS "Building Rust with ${cargo} and ${rustc}")
        set(SCORPIO_UDP_CARGO "${cargo}" PARENT_SCOPE)
        set(SCORPIO_UDP_RUSTC "${rustc}" PARENT_SCOPE)
        return()
      endif()
    endif()
  endforeach()

  message(FATAL_ERROR
    "No rustc ${minimum} or newer with cargo found. On Ubuntu: apt install cargo-1.89 rustc-1.89")
endfunction()
