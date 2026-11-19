// Tracktion Graph: LockFreeMultiThreadedNodePlayer, the multi-threaded audio
// graph player inside Tracktion Engine (Waveform's engine). Architecturally
// the closest relative to audiograph: per-node atomic dependency counters, a
// lock-free MPMC ready queue, and the audio thread helps drain it.
//
// Variants pick its ThreadPoolStrategy:
//   rt       realTime             (the player's own default: spin/yield/sleep)
//   semhyb   lightweightSemHybrid (what Tracktion Engine's playback uses)
//   hybrid | cv | sem | lwsem     the remaining strategies
#include "spec.h"

#include <tracktion_graph/tracktion_graph.h>

#include <os/workgroup.h>
namespace juce {
// Defined in juce_audio_basics; declared in a native header JUCE does not
// export. Wraps a raw os_workgroup_t the way JUCE's CoreAudio device does.
AudioWorkgroup makeRealAudioWorkgroup(os_workgroup_t handle);
} // namespace juce

#include <cstdio>
#include <cstdlib>

namespace bench {
namespace {

namespace tg = tracktion::graph;

class KNode final : public tg::Node {
public:
  KNode(const NodeSpec &spec, size_t idx) : state(spec.init), id(idx + 1) {
    // The kernel overwrites its whole output, so skip the per-block clear.
    setOptimisations({tg::ClearBuffers::no, tg::AllocateAudioBuffer::yes,
                      tg::ShareOutputBuffer::no});
  }

  tg::NodeProperties getNodeProperties() override {
    tg::NodeProperties p;
    p.hasAudio = true;
    p.hasMidi = false;
    p.numberOfChannels = 1;
    p.nodeID = id;
    return p;
  }

  std::vector<tg::Node *> getDirectInputNodes() override { return inputs; }

  bool isReadyToProcess() override {
    for (auto *n : inputs)
      if (!n->hasProcessed())
        return false;
    return true;
  }

  void prepareToPlay(const tg::PlaybackInitialisationInfo &) override {
    inPtrs.resize(inputs.size());
  }

  void process(ProcessContext &pc) override {
    for (size_t i = 0; i < inputs.size(); i++)
      inPtrs[i] = inputs[i]->getProcessedOutput().audio.getChannel(0).data.data;
    run_kernel(&state, inPtrs.data(), pc.buffers.audio.getChannel(0).data.data,
               (int)pc.numSamples);
  }

  NodeState state;
  size_t id;
  std::vector<tg::Node *> inputs;
  std::vector<const float *> inPtrs;
  // The sink owns every other node so the graph has a single root.
  std::vector<std::unique_ptr<tg::Node>> owned;
};

tg::ThreadPoolStrategy strategy_for(const std::string &v) {
  if (v == "semhyb")
    return tg::ThreadPoolStrategy::lightweightSemHybrid;
  if (v == "hybrid")
    return tg::ThreadPoolStrategy::hybrid;
  if (v == "cv")
    return tg::ThreadPoolStrategy::conditionVariable;
  if (v == "sem")
    return tg::ThreadPoolStrategy::semaphore;
  if (v == "lwsem")
    return tg::ThreadPoolStrategy::lightweightSemaphore;
  if (v.empty() || v == "rt")
    return tg::ThreadPoolStrategy::realTime;
  fprintf(stderr, "tracktion: unknown variant '%s'\n", v.c_str());
  exit(2);
}

struct Tracktion final : Engine {
  std::unique_ptr<tg::LockFreeMultiThreadedNodePlayer> player;
  tracktion_engine::MidiMessageArray midi;
  int64_t pos = 0;

  void build(const Spec &spec, int block, int sr, int threads,
             const std::string &variant) override {
    size_t n = spec.nodes.size();
    std::vector<std::unique_ptr<KNode>> nodes(n);
    for (size_t i = 0; i < n; i++)
      nodes[i] = std::make_unique<KNode>(spec.nodes[i], i);
    for (size_t i = 0; i < n; i++)
      for (int src : spec.nodes[i].inputs)
        nodes[i]->inputs.push_back(nodes[(size_t)src].get());
    std::unique_ptr<KNode> root = std::move(nodes[n - 1]);
    for (size_t i = 0; i + 1 < n; i++)
      root->owned.push_back(std::move(nodes[i]));

    player = std::make_unique<tg::LockFreeMultiThreadedNodePlayer>(
        tg::getPoolCreatorFunction(strategy_for(variant)),
        g_workgroup
            ? juce::makeRealAudioWorkgroup((os_workgroup_t)g_workgroup)
            : juce::AudioWorkgroup());
    player->setNumThreads((size_t)(threads - 1));
    player->setNode(std::move(root), (double)sr, block);
  }

  void process(float *out, int n) override {
    memset(out, 0, sizeof(float) * (size_t)n); // the player adds into dest
    float *chans[1] = {out};
    auto view = choc::buffer::createChannelArrayView(
        chans, 1, (choc::buffer::FrameCount)n);
    midi.clear();
    tg::Node::ProcessContext pc{(choc::buffer::FrameCount)n,
                                juce::Range<int64_t>(pos, pos + n),
                                {view, midi}};
    player->process(pc);
    pos += n;
  }

  void shutdown() override { player.reset(); }
};

} // namespace

Engine *make_tracktion() { return new Tracktion(); }

} // namespace bench
