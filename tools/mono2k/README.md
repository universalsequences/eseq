# Mono 2K factory instruments

`generate.py` writes the sixteen `content/instruments/Synths/M2K *` instruments
(dsp.lisp, ui.lisp, preset bank) and their `Mono 2K` browser group. They are a
port of the sound machines and track chain of MONO2K, a firmware for the
M-VAVE FM-1 by Sequencist (https://github.com/InigoHernandez/mono2k,
GPL-3.0-only). Edit the generator, then run it:

    python3 tools/mono2k/generate.py

`data/` holds what the generator needs from the firmware (its factory sounds
and DIGI-WAV wave banks). `extract.py /path/to/mono2k` rebuilds it from a
checkout; it compiles `firmware_ref.c` against the firmware's unity build.

`firmware_ref.c` also renders one track of the real firmware to raw float32
stereo, which is how the port was checked: every preset rendered by the
firmware and by the compiled instrument (tools/audition) agrees in level,
envelope and spectrum, noise aside.

    cc -O2 -w -I$M2K/firmware/src -I$M2K/firmware/gen -o ref tools/mono2k/firmware_ref.c
    ./ref out.f32 <machine> <midi note> <seconds> <gate seconds> <key 0|1> [init] [kit_index=value ...]
