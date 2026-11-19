// Floor: the same kernels run in topological order on the calling thread with
// no scheduler at all. Every engine's single-thread time minus this is pure
// framework overhead.
#include "spec.h"

#include <cstdlib>

namespace bench {
namespace {

struct Serial final : Engine {
  std::vector<NodeState> state;
  std::vector<float *> out;
  std::vector<std::vector<const float *>> in;
  int sink = 0;

  void build(const Spec &spec, int block, int, int,
             const std::string &) override {
    size_t n = spec.nodes.size();
    state.resize(n);
    out.resize(n);
    in.resize(n);
    for (size_t i = 0; i < n; i++) {
      state[i] = spec.nodes[i].init;
      void *p = nullptr;
      posix_memalign(&p, 64, sizeof(float) * (size_t)block);
      memset(p, 0, sizeof(float) * (size_t)block);
      out[i] = (float *)p;
    }
    for (size_t i = 0; i < n; i++)
      for (int src : spec.nodes[i].inputs)
        in[i].push_back(out[(size_t)src]);
    sink = spec.sink();
  }

  void process(float *dst, int n) override {
    for (size_t i = 0; i < state.size(); i++)
      run_kernel(&state[i], in[i].data(), out[i], n);
    memcpy(dst, out[(size_t)sink], sizeof(float) * (size_t)n);
  }
};

} // namespace

Engine *make_serial() { return new Serial(); }

} // namespace bench
