cmake_minimum_required(VERSION 3.22)
project(audiograph_bench VERSION 0.1.0 LANGUAGES C CXX OBJC OBJCXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)
set(CMAKE_OSX_DEPLOYMENT_TARGET "14.0" CACHE STRING "")
if(NOT CMAKE_BUILD_TYPE)
  set(CMAKE_BUILD_TYPE Release)
endif()

set(TP ${CMAKE_CURRENT_SOURCE_DIR}/third_party)
set(AG ${CMAKE_CURRENT_SOURCE_DIR}/../../crates/sequencer/audiograph)

if(NOT EXISTS ${TP}/tracktion_engine/modules/juce/CMakeLists.txt OR
   NOT EXISTS ${TP}/taskflow/taskflow/taskflow.hpp)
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
