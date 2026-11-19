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
