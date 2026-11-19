// Stand-in for ossia::graph_node. libossia's parallel executor touches a node
// only through these two members and hands it back to the callback the host
// installs with set_task_executor(); the real class (ports, tokens, state) is
// what score's own callback works on and is not part of the scheduler.
#pragma once
#include <string_view>
namespace ossia {
struct graph_node {
  int id = 0;
  bool not_threadable() const noexcept { return false; }
  std::string_view label() const noexcept { return {}; }
};
}
