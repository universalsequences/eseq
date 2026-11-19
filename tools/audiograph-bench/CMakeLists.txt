cmake_minimum_required(VERSION 3.22)
project(audiograph_bench VERSION 0.1.0 LANGUAGES C CXX OBJC OBJCXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_OSX_DEPLOYMENT_TARGET "14.0" CACHE STRING "")
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE Release)
endif()

set(TP ${CMAKE_CURRENT_SOURCE_DIR}/third_party)
# Overridable so an experiment can build against another copy of the sources.
set(AG ${CMAKE_CURRENT_SOURCE_DIR}/../../crates/sequencer/audiograph CACHE PATH "audiograph sources")

if(NOT EXISTS ${TP}/tracktion_engine/modules/juce/CMakeLists.txt OR
   NOT EXISTS ${TP}/taskflow/taskflow/taskflow.hpp OR
   NOT EXISTS ${TP}/supercollider/server/supernova/dsp_thread_queue/dsp_thread.hpp OR
   NOT EXISTS ${TP}/nova-tt/nova-tt/pause.hpp OR
   NOT EXISTS ${TP}/libossia/src/ossia/dataflow/exec_pool.hpp OR
   NOT EXISTS ${TP}/boost/boost_1_88_0/boost/version.hpp)
  message(FATAL_ERROR "third_party is missing: run ./fetch_deps.sh first")
endif()

# --- audiograph: same sources and -O2 as crates/sequencer/build.rs ----------
add_library(audiograph STATIC
  ${AG}/graph_api.c ${AG}/graph_edit.c ${AG}/graph_engine.c
  ${AG}/graph_profile.c ${AG}/graph_nodes.c ${AG}/hot_swap.c
  ${AG}/ready_queue.c ${AG}/wrapper.c
  src/audiograph_shim.c)
target_include_directories(audiograph PUBLIC ${AG})
set_target_properties(audiograph PROPERTIES C_STANDARD 11)
target_compile_options(audiograph PRIVATE -O2 -pthread -w)
# For scheduler experiments: extra -D for the audiograph sources only, e.g.
#   cmake -B build -DAG_EXTRA_DEFS="AUDIOGRAPH_WORKER_EMPTY_SPINS=1024"
set(AG_EXTRA_DEFS "" CACHE STRING "extra compile definitions for audiograph")
target_compile_definitions(audiograph PRIVATE ${AG_EXTRA_DEFS})

# --- Tracktion Graph (via JUCE's module system) ------------------------------
add_subdirectory(${TP}/tracktion_engine/modules/juce juce EXCLUDE_FROM_ALL)
juce_add_modules(ALIAS_NAMESPACE tracktion
  ${TP}/tracktion_engine/modules/tracktion_core
  ${TP}/tracktion_engine/modules/tracktion_graph)

juce_add_console_app(agbench PRODUCT_NAME "agbench")
target_sources(agbench PRIVATE
  src/main.cpp
  src/engine_serial.cpp
  src/engine_audiograph.cpp
  src/engine_tracktion.mm
  src/engine_taskflow.cpp
  src/engine_rack.cpp)
target_compile_options(agbench PRIVATE -Werror=format)
# engine_tracktion is .mm because os_workgroup_t is an Objective-C object type
# in JUCE's own translation units; juce::makeRealAudioWorkgroup only links if
# the adapter is compiled the same way.
set(CMAKE_OBJCXX_STANDARD 20)
target_include_directories(agbench PRIVATE ${TP}/taskflow)

# supernova and libossia each get their own object library because they need
# different Boosts: supernova the subset SuperCollider vendors, libossia a
# full release. SYSTEM: their warnings are not ours to fix.
add_library(eng_supernova OBJECT src/engine_supernova.cpp)
target_include_directories(eng_supernova SYSTEM PRIVATE
  ${TP}/supercollider/server/supernova
  ${TP}/supercollider/common
  ${TP}/supercollider/include/common
  ${TP}/supercollider/external_libraries/boost
  ${TP}/supercollider/external_libraries/boost_sync/include
  ${TP}/nova-tt)

# libossia's parallel executor shares a header with its graph classes, which
# need the whole library. Cut the header where those begin.
file(READ ${TP}/libossia/src/ossia/dataflow/graph/graph_parallel_impl.hpp OSSIA_PAR)
string(FIND "${OSSIA_PAR}" "#include <ossia/dataflow/graph/graph_static.hpp>" OSSIA_CUT)
if(OSSIA_CUT LESS 0)
  message(FATAL_ERROR "graph_parallel_impl.hpp no longer has the expected split point")
endif()
string(SUBSTRING "${OSSIA_PAR}" 0 ${OSSIA_CUT} OSSIA_PAR_HEAD)
file(WRITE ${CMAKE_CURRENT_BINARY_DIR}/ossia_gen/ossia_parallel_head.hpp "${OSSIA_PAR_HEAD}")

add_library(eng_ossia OBJECT src/engine_ossia.cpp)
target_include_directories(eng_ossia PRIVATE src/ossia_shim src)
target_include_directories(eng_ossia SYSTEM PRIVATE
  ${CMAKE_CURRENT_BINARY_DIR}/ossia_gen
  ${TP}/libossia/src
  ${TP}/concurrentqueue
  ${TP}/SmallFunction/smallfun/include
  ${TP}/boost/boost_1_88_0)

foreach(t eng_supernova eng_ossia)
  target_compile_options(${t} PRIVATE -O3)
endforeach()
target_sources(agbench PRIVATE
  $<TARGET_OBJECTS:eng_supernova> $<TARGET_OBJECTS:eng_ossia>)
target_compile_definitions(agbench PRIVATE
  JUCE_WEB_BROWSER=0
  JUCE_USE_CURL=0
  JUCE_MODAL_LOOPS_PERMITTED=0
  JUCE_DISABLE_JUCE_VERSION_PRINTING=1
  TRACKTION_UNIT_TESTS=0
  TRACKTION_BENCHMARKS=0)
target_link_libraries(agbench PRIVATE
  audiograph
  tracktion::tracktion_graph
  tracktion::tracktion_core
  juce::juce_audio_formats
  juce::juce_recommended_config_flags
  juce::juce_recommended_lto_flags)
