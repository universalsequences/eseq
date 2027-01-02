"""eseq-stems: one song in, stems + analysis.json + notes.json out.

Protocol (docs/package-native-tools-spec.md §5.2, v1):
  argv:   eseq-stems [--eseq-tool-protocol 1]
  stdin:  {"input": "/abs/song.wav", "out_dir": "/abs/dir", "recipe": "fission-small"}  then EOF
  stdout: NDJSON only:
          {"event":"progress","stage":"separate","stage_fraction":0.4,"fraction":0.26,"progress":{...}}
          ... then exactly one of
          {"event":"done","result":{...}}
          {"event":"error","message":"...","error":"..."}
  stderr: library logs; exit status 0 on done, 1 on error.
"""

from __future__ import annotations

import json
import sys
import traceback


def main() -> int:
    from . import progress

    progress.claim_stdout()
    args = sys.argv[1:]
    if args and args != ["--eseq-tool-protocol", "1"]:
        progress.error(f"unsupported arguments {args!r}; expected none or --eseq-tool-protocol 1")
        return 2
    try:
        request = json.loads(sys.stdin.read())
        if not isinstance(request, dict) or "input" not in request or "out_dir" not in request:
            raise ValueError('request must be a JSON object with "input" and "out_dir"')
        from . import pipeline

        result = pipeline.run(request)
    except Exception as exc:  # report every failure on the protocol stream
        traceback.print_exc(file=sys.stderr)
        progress.error(f"{type(exc).__name__}: {exc}")
        return 1
    progress.done(result)
    return 0


if __name__ == "__main__":
    sys.exit(main())
