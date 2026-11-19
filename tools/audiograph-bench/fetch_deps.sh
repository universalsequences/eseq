#!/bin/sh
# Fetch the engines audiograph is benchmarked against, pinned to exact commits.
# Idempotent. Everything lands in third_party/ (gitignored).
set -eu
cd "$(dirname "$0")"
mkdir -p third_party

fetch() { # dir url sha
  if [ "$(git -C "third_party/$1" rev-parse HEAD 2>/dev/null || true)" = "$3" ]; then
    echo "$1 already at $3"
    return
  fi
  rm -rf "third_party/$1"
  mkdir -p "third_party/$1"
  git -C "third_party/$1" init -q
  git -C "third_party/$1" remote add origin "$2"
  git -C "third_party/$1" fetch -q --depth 1 origin "$3"
  git -C "third_party/$1" checkout -q FETCH_HEAD
  echo "$1 fetched at $3"
}

# Tracktion Engine (GPLv3/commercial) — provides tracktion_graph.
fetch tracktion_engine https://github.com/Tracktion/tracktion_engine.git \
  c6293127cdc0a8488aea2ae0907f4709ee89c228
# JUCE at the commit tracktion_engine's submodule pins (its .gitmodules uses an
# ssh URL, so fetch it over https by hand).
fetch tracktion_engine/modules/juce https://github.com/juce-framework/JUCE.git \
  7ff644f65d7daa1428c34b9738ebb5c449dc9172
# Taskflow (MIT), header-only.
fetch taskflow https://github.com/taskflow/taskflow.git \
  9d9cea031a7f4c8ec97179668c34ee47378e5a99

# SuperCollider (GPLv3) — only supernova's scheduler headers and the Boost it
# vendors for them, via a sparse, blobless fetch (the full tree is ~1 GB).
# Pinned to develop: the 3.14.1 release's headers use std::allocator::rebind,
# which C++20 removed.
SC_SHA=654c970e60028a186fc17ce31acbaa0087648623
if [ "$(git -C third_party/supercollider rev-parse HEAD 2>/dev/null || true)" = "$SC_SHA" ]; then
  echo "supercollider already at $SC_SHA"
else
  rm -rf third_party/supercollider
  mkdir -p third_party/supercollider
  git -C third_party/supercollider init -q
  git -C third_party/supercollider remote add origin \
    https://github.com/supercollider/supercollider.git
  git -C third_party/supercollider sparse-checkout set --no-cone \
    /server/supernova/dsp_thread_queue/ /server/supernova/utilities/ \
    /external_libraries/boost/boost/ /external_libraries/boost_sync/ \
    /common/malloc_aligned.hpp /include/common/function_attributes.h /COPYING
  git -C third_party/supercollider fetch -q --depth 1 --filter=blob:none origin "$SC_SHA"
  git -C third_party/supercollider checkout -q FETCH_HEAD
  echo "supercollider fetched at $SC_SHA"
fi
# nova-tt (the commit SuperCollider's submodule pins): pause.hpp, mlock.hpp.
fetch nova-tt https://github.com/timblechmann/nova-tt.git \
  b497ec33a733c84d53e4295955d1033e0add7dae

# libossia (LGPLv3) — its parallel executor, worker pool and the few detail
# headers they include; the rest is stood in for by src/ossia_shim/.
OSSIA_SHA=17055a74d28a57407f9c8790547c467c87070470
if [ "$(git -C third_party/libossia rev-parse HEAD 2>/dev/null || true)" = "$OSSIA_SHA" ]; then
  echo "libossia already at $OSSIA_SHA"
else
  rm -rf third_party/libossia
  mkdir -p third_party/libossia
  git -C third_party/libossia init -q
  git -C third_party/libossia remote add origin https://github.com/ossia/libossia.git
  git -C third_party/libossia sparse-checkout set --no-cone \
    /src/ossia/dataflow/exec_pool.hpp \
    /src/ossia/dataflow/graph/graph_parallel_impl.hpp \
    /src/ossia/detail/small_vector.hpp /src/ossia/detail/pod_vector.hpp \
    /src/ossia/detail/thread.hpp /src/ossia/detail/disable_fpe.hpp /LICENSE
  git -C third_party/libossia fetch -q --depth 1 --filter=blob:none origin "$OSSIA_SHA"
  git -C third_party/libossia checkout -q FETCH_HEAD
  echo "libossia fetched at $OSSIA_SHA"
fi
# The commits libossia's submodules pin.
fetch concurrentqueue https://github.com/jcelerier/concurrentqueue.git \
  da14b8bf89beb4af434ec94faa2fa5d84f1d2be1
fetch SmallFunction https://github.com/jcelerier/SmallFunction.git \
  a1a050d1656b40b02f542a7fdbfe0933e4e18135
# Boost headers for libossia (supernova uses the subset SuperCollider vendors).
BOOST_SHA256=3621533e820dcab1e8012afd583c0c73cf0f77694952b81352bf38c1488f9cb4
if [ -f third_party/boost/boost_1_88_0/boost/version.hpp ]; then
  echo "boost 1.88.0 already present"
else
  rm -rf third_party/boost
  mkdir -p third_party/boost
  curl -fsSL -o third_party/boost/boost.tar.gz \
    https://archives.boost.io/release/1.88.0/source/boost_1_88_0.tar.gz
  echo "$BOOST_SHA256  third_party/boost/boost.tar.gz" | shasum -a 256 -c - >/dev/null
  tar -xzf third_party/boost/boost.tar.gz -C third_party/boost \
    boost_1_88_0/boost boost_1_88_0/LICENSE_1_0.txt
  rm third_party/boost/boost.tar.gz
  echo "boost 1.88.0 headers fetched"
fi
