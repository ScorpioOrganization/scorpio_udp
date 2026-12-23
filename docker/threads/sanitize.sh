#!/bin/bash
# Builds and tests with one sanitizer, inside the image of scripts/sanitize.sh. Usage: sanitize.sh address|thread
set -eu
mode="$1"
build="$PWD/target/sanitize/$mode"
triple="$(rustc -vV | sed -n 's/^host: //p')"
export ASAN_OPTIONS=detect_leaks=1
export LSAN_OPTIONS="suppressions=$PWD/docker/threads/lsan.supp:print_suppressions=0"
export UBSAN_OPTIONS=print_stacktrace=1
export TSAN_OPTIONS="suppressions=$PWD/docker/threads/tsan.supp"

# The standard library is built with the sanitizer too. Otherwise the thread sanitizer does not see how it hands memory
# from one thread to another, and reports it as a race.
rust() {
    RUSTFLAGS="-Zsanitizer=$mode -Cforce-frame-pointers=yes -g" cargo "+$NIGHTLY" "$@" --release --locked \
        -Zbuild-std --target "$triple" --target-dir "$build/rust"
}
echo "== $mode: Rust"
# Not scorpio_udp_core, which has no `unsafe` and no threads.
rust test --tests -p scorpio_udp -p scorpio_udp_ffi

echo "== $mode: C and C++"
rust build -p scorpio_udp_ffi
# The names that rustc gives to memcpy and others are not in the thread sanitizer of GCC, which watches the plain ones
library="$build/libscorpio_udp_ffi.a"
objcopy --redefine-sym __tsan_memcpy=memcpy --redefine-sym __tsan_memmove=memmove --redefine-sym __tsan_memset=memset \
    "$build/rust/$triple/release/libscorpio_udp_ffi.a" "$library"
case "$mode" in
    address) flags="-fsanitize=address,undefined -fno-sanitize-recover=all" ;;
    thread) flags="-fsanitize=thread" ;;
esac
flags="$flags -O1 -g -fno-omit-frame-pointer -Wall -Wextra -Wpedantic -Wshadow -Icrates/scorpio_udp_ffi/include"
builds=()
tests=ros/scorpio_udp_ffi_test/test
# shellcheck disable=SC2086
gcc -std=c11 $flags -c "$tests/c_echo.c" -o "$build/c_echo.o"
for name in test_delivery test_connections test_wrapper; do
    # shellcheck disable=SC2086
    g++ -std=c++17 $flags "$tests/$name.cpp" "$build/c_echo.o" "$library" -lgtest_main -lgtest -lpthread -ldl -lm \
        -o "$build/$name" &
    builds+=($!)
done
for pid in "${builds[@]}"; do wait "$pid"; done
for name in test_delivery test_connections test_wrapper; do
    timeout 300 "$build/$name"
done
