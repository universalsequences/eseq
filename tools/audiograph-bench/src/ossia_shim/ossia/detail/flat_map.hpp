// Stand-in for ossia/detail/flat_map.hpp (thread.hpp's thread_specs type).
#pragma once
#include <boost/container/flat_map.hpp>
namespace ossia {
template <typename K, typename V>
using flat_map = boost::container::flat_map<K, V>;
}
