#include <gtest/gtest.h>

#include <scorpio_udp_ffi/scorpio_udp_ffi.h>

extern "C" const char * version_through_shared(void);

TEST(Link, VersionMatchesThePackage)
{
  EXPECT_STREQ(scorpio_udp_ffi_version(), EXPECTED_VERSION);
}

TEST(Link, WorksThroughASharedLibrary)
{
  EXPECT_STREQ(version_through_shared(), EXPECTED_VERSION);
}
