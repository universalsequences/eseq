// Shared graph description + DSP kernels.
//
// Every engine adapter is handed the same Spec and calls the same run_kernel()
// for each node, so the only thing that differs between engines is how nodes
// are scheduled across threads and how buffers are handed between them.
#pragma once

#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

namespace bench {

enum Kind : int32_t { OSC = 0, FM = 1, MUL = 2, SUM = 3, BIQ = 4, LOAD = 5 };

constexpr int kMaxSections = 16;

// Plain-old-data so engines that own node memory (audiograph) can memcpy it.
struct NodeState {
  int32_t kind = OSC;
  int32_t nin = 0;
  int32_t sections = 0; // BIQ: number of cascaded biquad sections (cost knob)
                        // LOAD: number of recursion steps to burn
  float gain = 1.0f;    // SUM
  float phase = 0.0f;   // OSC / FM
  float inc = 0.0f;     // OSC / FM: frequency / sample rate
  float z[2 * kMaxSections] = {};
};

struct NodeSpec {
  NodeState init;
  std::vector<int> inputs; // indices of upstream nodes; always < own index
};

struct Spec {
  std::string name;
  std::vector<NodeSpec> nodes; // topologically ordered; last node is the sink
  int sink() const { return (int)nodes.size() - 1; }
  size_t edges() const {
    size_t e = 0;
    for (auto &n : nodes)
      e += n.inputs.size();
    return e;
  }
};

// One output per node. `in` holds `st->nin` mono input pointers.
inline void run_kernel(NodeState *st, const float *const *in, float *out,
                       int n) {
  switch (st->kind) {
  case OSC: {
    float phase = st->phase, inc = st->inc;
    for (int i = 0; i < n; i++) {
      out[i] = sinf(6.2831853f * phase);
      phase += inc;
      if (phase >= 1.0f)
        phase -= 1.0f;
    }
    st->phase = phase;
    break;
  }
  case FM: {
    const float *pm = in[0];
    float phase = st->phase, inc = st->inc;
    for (int i = 0; i < n; i++) {
      out[i] = sinf(6.2831853f * (phase + pm[i]));
      phase += inc;
      if (phase >= 1.0f)
        phase -= 1.0f;
    }
    st->phase = phase;
    break;
  }
  case MUL: {
    const float *a = in[0], *b = in[1];
    for (int i = 0; i < n; i++)
      out[i] = a[i] * b[i];
    break;
  }
  case SUM: {
    const float g = st->gain;
    const float *a = in[0];
    for (int i = 0; i < n; i++)
      out[i] = a[i] * g;
    for (int k = 1; k < st->nin; k++) {
      const float *b = in[k];
      for (int i = 0; i < n; i++)
        out[i] += b[i] * g;
    }
    break;
  }
  case BIQ: {
    // Cascade of identical gentle low-pass sections (transposed direct form
    // II). The recursion cannot be vectorised, so cost scales linearly with
    // `sections` — a stand-in for "a real effect lives in this node".
    const float b0 = 0.2929f, b1 = 0.5858f, b2 = 0.2929f;
    const float a1 = -0.0000f, a2 = 0.1716f;
    const float *x = in[0];
    if (out != x)
      memcpy(out, x, sizeof(float) * (size_t)n);
    for (int s = 0; s < st->sections; s++) {
      float z1 = st->z[2 * s], z2 = st->z[2 * s + 1];
      for (int i = 0; i < n; i++) {
        float v = out[i];
        float y = b0 * v + z1;
        z1 = b1 * v - a1 * y + z2;
        z2 = b2 * v - a2 * y;
        out[i] = y;
      }
      // Keep denormals out of the measurement on every engine alike.
      st->z[2 * s] = (fabsf(z1) < 1e-20f) ? 0.0f : z1;
      st->z[2 * s + 1] = (fabsf(z2) < 1e-20f) ? 0.0f : z2;
    }
    break;
  }
  case LOAD: {
    // A node replayed from a profile of a real project: mix the inputs (or
    // make a ramp if there are none), then burn `sections` steps of a
    // one-pole recursion. The recursion cannot be vectorised or skipped (its
    // final state is added to the output), so the node costs a fixed amount
    // of time that is set from the measured cost of the real node.
    const float g = st->gain;
    if (st->nin == 0) {
      float phase = st->phase, inc = st->inc;
      for (int i = 0; i < n; i++) {
        out[i] = phase - 0.5f;
        phase += inc;
        if (phase >= 1.0f)
          phase -= 1.0f;
      }
      st->phase = phase;
    } else {
      const float *a = in[0];
      for (int i = 0; i < n; i++)
        out[i] = a[i] * g;
      for (int k = 1; k < st->nin; k++) {
        const float *b = in[k];
        for (int i = 0; i < n; i++)
          out[i] += b[i] * g;
      }
    }
    float z = st->z[0];
    int left = st->sections;
    while (left > 0) {
      int m = left < n ? left : n;
      for (int i = 0; i < m; i++)
        z = z * 0.999f + out[i] * 0.001f;
      left -= m;
    }
    st->z[0] = (fabsf(z) < 1e-20f) ? 0.0f : z;
    if (st->sections > 0) {
      const float dc = 1e-3f * z;
      for (int i = 0; i < n; i++)
        out[i] += dc;
    }
    break;
  }
  }
}

// ---------------------------------------------------------------------------
// Workloads
// ---------------------------------------------------------------------------

inline int add(Spec &s, Kind k, std::vector<int> inputs, float hz = 0,
               int sections = 0, float gain = 1.0f, int sr = 48000) {
  NodeSpec n;
  n.init.kind = k;
  n.init.nin = (int)inputs.size();
  n.init.sections = sections;
  n.init.gain = gain;
  n.init.inc = hz / (float)sr;
  n.inputs = std::move(inputs);
  s.nodes.push_back(std::move(n));
  return (int)s.nodes.size() - 1;
}

// `voices` independent 4-node FM voices summed into one output. Wide and
// shallow with cheap nodes: stresses queue throughput and worker wake-up.
inline Spec make_fm(int voices) {
  Spec s;
  s.name = "fm";
  std::vector<int> outs;
  for (int i = 0; i < voices; i++) {
    float h = (float)(i % 40 + 1);
    int b = add(s, OSC, {}, 330.0f * h * 0.05f);
    int c = add(s, OSC, {}, 0.1f * h);
    int m = add(s, MUL, {b, c});
    outs.push_back(add(s, FM, {m}, 220.0f * h * 0.05f));
  }
  add(s, SUM, outs, 0, 0, 1.0f / (float)voices);
  return s;
}

// `chains` parallel chains of `depth` serial 1-section filters. Nodes are
// tiny and strictly ordered within a chain: stresses per-node dispatch cost.
inline Spec make_chains(int chains, int depth) {
  Spec s;
  s.name = "chains";
  std::vector<int> outs;
  for (int c = 0; c < chains; c++) {
    int prev = add(s, OSC, {}, 55.0f * (float)(c % 32 + 1));
    for (int d = 0; d < depth; d++)
      prev = add(s, BIQ, {prev}, 0, 1);
    outs.push_back(prev);
  }
  add(s, SUM, outs, 0, 0, 1.0f / (float)chains);
  return s;
}

// DAW-shaped session: `tracks` tracks of (source -> 6 effects), grouped 8 to
// a bus with 2 bus effects, into a master with 1 effect. Nodes are heavy
// enough that the DSP, not the scheduler, should dominate.
inline Spec make_mixer(int tracks, int sections) {
  Spec s;
  s.name = "mixer";
  std::vector<int> busIns, masterIns;
  for (int t = 0; t < tracks; t++) {
    int prev = add(s, OSC, {}, 40.0f * (float)(t % 48 + 1));
    for (int fx = 0; fx < 6; fx++)
      prev = add(s, BIQ, {prev}, 0, sections);
    busIns.push_back(prev);
    if (busIns.size() == 8 || t == tracks - 1) {
      int bus = add(s, SUM, busIns, 0, 0, 1.0f / (float)busIns.size());
      bus = add(s, BIQ, {bus}, 0, sections);
      bus = add(s, BIQ, {bus}, 0, sections);
      masterIns.push_back(bus);
      busIns.clear();
    }
  }
  int master = add(s, SUM, masterIns, 0, 0, 1.0f / (float)masterIns.size());
  add(s, BIQ, {master}, 0, sections);
  return s;
}

// Random layered DAG with fan-in 1..3 and shared outputs (real fan-out), so
// readiness order is irregular. Every node is reachable from the sink.
inline Spec make_dag(int layers, int width) {
  Spec s;
  s.name = "dag";
  uint32_t rng = 0x9e3779b9u;
  auto next = [&rng]() {
    rng ^= rng << 13;
    rng ^= rng >> 17;
    rng ^= rng << 5;
    return rng;
  };
  std::vector<int> prev, all;
  std::vector<char> consumed;
  for (int l = 0; l < layers; l++) {
    std::vector<int> cur;
    for (int w = 0; w < width; w++) {
      int id;
      if (l == 0) {
        id = add(s, OSC, {}, 30.0f * (float)(w % 40 + 1));
      } else {
        int nin = 1 + (int)(next() % 3);
        std::vector<int> ins;
        for (int k = 0; k < nin; k++) {
          int cand = prev[next() % prev.size()];
          bool dup = false;
          for (int e : ins)
            dup |= (e == cand);
          if (!dup)
            ins.push_back(cand);
        }
        for (int e : ins)
          consumed[(size_t)e] = 1;
        if (ins.size() == 1)
          id = add(s, BIQ, ins, 0, 4);
        else if (ins.size() == 2)
          id = add(s, MUL, ins);
        else
          id = add(s, SUM, ins, 0, 0, 1.0f / 3.0f);
      }
      consumed.push_back(0);
      cur.push_back(id);
    }
    prev = cur;
  }
  std::vector<int> tail;
  for (int i = 0; i < (int)s.nodes.size(); i++)
    if (!consumed[(size_t)i])
      tail.push_back(i);
  add(s, SUM, tail, 0, 0, 1.0f / (float)tail.size());
  return s;
}

// A graph written by tools/audiograph-bench/profile_to_spec.py from a profile
// of a real project. Text, one node per line after the header:
//   agspec 1 <name> <node count>
//   <steps> <gain> <inc> <nin> <input index>...
// Nodes are topologically ordered and the last one is the sink.
inline Spec load_spec(const std::string &path) {
  Spec s;
  FILE *f = fopen(path.c_str(), "r");
  char name[128];
  int version = 0, count = 0;
  if (!f || fscanf(f, "agspec %d %127s %d", &version, name, &count) != 3 ||
      version != 1) {
    fprintf(stderr, "cannot read spec %s\n", path.c_str());
    exit(2);
  }
  s.name = name;
  for (int i = 0; i < count; i++) {
    int steps = 0, nin = 0;
    float gain = 1.0f, inc = 0.0f;
    if (fscanf(f, "%d %f %f %d", &steps, &gain, &inc, &nin) != 4) {
      fprintf(stderr, "spec %s: bad node %d\n", path.c_str(), i);
      exit(2);
    }
    std::vector<int> ins((size_t)nin);
    for (int k = 0; k < nin; k++)
      if (fscanf(f, "%d", &ins[(size_t)k]) != 1 || ins[(size_t)k] < 0 ||
          ins[(size_t)k] >= i) {
        fprintf(stderr, "spec %s: bad input on node %d\n", path.c_str(), i);
        exit(2);
      }
    int id = add(s, LOAD, std::move(ins), 0, steps, gain);
    s.nodes[(size_t)id].init.inc = inc;
  }
  fclose(f);
  return s;
}

// ---------------------------------------------------------------------------
// Engine interface
// ---------------------------------------------------------------------------

struct Engine {
  virtual ~Engine() = default;
  // `threads` is the total number of threads allowed to run DSP, including
  // the caller of process() where the engine lets the caller help.
  virtual void build(const Spec &spec, int block, int sr, int threads,
                     const std::string &variant) = 0;
  // Render one mono block of `n` frames into `out`.
  virtual void process(float *out, int n) = 0;
  virtual void shutdown() {}
};

// os_workgroup_interval_t for this run, or null. Engines that support audio
// workgroups have their helper threads join it, as they would under a real
// CoreAudio device.
extern void *g_workgroup;

Engine *make_serial();
Engine *make_audiograph();
Engine *make_tracktion();
Engine *make_taskflow();
Engine *make_supernova();
Engine *make_ossia();
Engine *make_rack();

} // namespace bench
