// Stand-in for ossia/detail/fmt.hpp. The executor only formats a message when
// a node throws, which the harness's kernels never do.
#pragma once
#include <cstdio>
namespace fmt {
template <typename... Args> inline void print(FILE *, const char *, Args &&...) {}
}
