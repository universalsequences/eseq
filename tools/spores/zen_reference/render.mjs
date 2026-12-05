#!/usr/bin/env node
// Golden-reference renderer for the zp-shield "halftime" zen graph (Spores).
//
// Builds the graph from halftime-ir.json (extract_ir.py) with the real zen
// compiler (the copy zequencer shipped, ~/code/visual-sampler/sequencer/src/zen),
// generates the same C that zequencer compiled to WASM (Target.C, double
// state), compiles it natively and renders a stereo raw-float input offline.
//
//   node render.mjs --in IN.f32 --out OUT.f32 [--sr 44100] [--bpm 120]
//        [--ht 0] [--gd 0] [--rv 0] [--rvw 0] [--fl 0] [--div 8]
//        [--no-noise] [--seed 1] [--emit-c FILE]
//
// IN/OUT are interleaved stereo float32. Control values are the curve-mapped
// channel values of zen-halftime-extract.md §2 (ht, gd 0..0.7, rv 0/1, rvw,
// fl); `controls()` derives every zen param from them exactly as the
// zequencer macros did. --div 3 selects the triplet granular delay time
// (k = 3, which zequencer selected whenever flanger > 0).
//
// Noise: zen.noise is C rand(); --seed fixes it. --no-noise replaces every
// zen.noise node with 0 so a port can be compared sample by sample with its
// randomness switched off (the eseq port exposes the same switch as
// `random` = 0).
//
// Divergences from zequencer. Two change the audio, each behind a flag that
// restores the original: the BPM glide starts at the tempo instead of 0
// (--tempo-glide), and the buffer write heads round to the frame instead of
// the double phase's occasional skipped frame (--raw-writer). The rest are
// outside the audio path: zen.message (telemetry) is the identity; the
// transport start click is `elapsed == 0`; params are constants for the
// whole render; each history write lands once per sample in its own scope
// (function-local histories in their function body), which is the semantics
// zequencer's history checker aims for. --probe A,B renders two internal
// nodes (IR id prefixes) instead of the outputs.

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ZEN_SRC = process.env.ZEN_SRC || path.join(os.homedir(), "code/visual-sampler/sequencer/src/zen");
const ZEN_NODE_MODULES = process.env.ZEN_NODE_MODULES || path.join(os.homedir(), "code/zen/node_modules");
const CACHE = process.env.SPORES_ZEN_CACHE || path.join(os.homedir(), ".cache/eseq-spores-zen");

function parseArgs(argv) {
  const a = { settledTempo: true, exactWriter: true, sr: 44100, bpm: 120, ht: 0, gd: 0, rv: 0, rvw: 0, fl: 0, div: 2, seed: 1, noise: true,
              ir: path.join(HERE, "halftime-ir.json") };
  for (let i = 2; i < argv.length; i++) {
    const k = argv[i];
    const v = () => argv[++i];
    switch (k) {
      case "--in": a.in = v(); break;
      case "--out": a.out = v(); break;
      case "--ir": a.ir = v(); break;
      case "--emit-c": a.emitC = v(); break;
      case "--probe": a.probe = v(); break;
      case "--no-noise": a.noise = false; break;
      case "--tempo-glide": a.settledTempo = false; break;
      case "--raw-writer": a.exactWriter = false; break;
      case "--div": a.div = Number(v()) === 3 ? 3 : 2; break;
      default:
        if (k.startsWith("--") && ["sr", "bpm", "ht", "gd", "rv", "rvw", "fl", "seed"].includes(k.slice(2))) {
          a[k.slice(2)] = Number(v());
        } else {
          throw new Error(`unknown argument ${k}`);
        }
    }
  }
  return a;
}

async function loadZen() {
  fs.mkdirSync(CACHE, { recursive: true });
  const entry = path.join(CACHE, "zen-entry.ts");
  const bundle = path.join(CACHE, "zen-bundle.cjs");
  fs.writeFileSync(entry, [
    `export * from ${JSON.stringify(path.join(ZEN_SRC, "index"))};`,
    `export { generateWASM } from ${JSON.stringify(path.join(ZEN_SRC, "wasm"))};`,
    `export { Context } from ${JSON.stringify(path.join(ZEN_SRC, "context"))};`,
    `export { Target } from ${JSON.stringify(path.join(ZEN_SRC, "targets"))};`,
    `export { defun, call, argument, nth } from ${JSON.stringify(path.join(ZEN_SRC, "functions"))};`,
    `export { biquad } from ${JSON.stringify(path.join(ZEN_SRC, "filters/biquad"))};`,
    "",
  ].join("\n"));
  const tsconfig = path.join(CACHE, "tsconfig.json");
  fs.writeFileSync(tsconfig, JSON.stringify({ compilerOptions: { target: "es2020" } }));
  const require = createRequire(path.join(ZEN_NODE_MODULES, "x.js"));
  const esbuild = require("esbuild");
  await esbuild.build({
    entryPoints: [entry], bundle: true, format: "cjs", platform: "node",
    outfile: bundle, nodePaths: [ZEN_NODE_MODULES], logLevel: "error",
    target: "es2020", tsconfig: tsconfig,
  });
  return createRequire(import.meta.url)(bundle);
}

// zen-halftime-extract.md §2: every zen param the macros drove, by node-id
// prefix. Unlisted params keep their stored value.
export function controls({ ht, gd, rv, rvw, fl, bpm, div }) {
  const htOn = ht > 0, gdOn = gd > 0;
  const gdt = gdOn ? (60 / (bpm * div)) * 44100 / 16 : 0.1;
  const st = (!htOn && (rv || gdOn)) ? 0 : -12;
  return {
    "536182": Math.max(gd, ht, rvw),                       // granulator wet
    "69fddb": 1.25 * gd,                                   // feedback amount
    "9d749e": gd,                                          // diffuser mix
    "978716": htOn ? 0 : 0.4,                              // reverb return
    "ad42ef": (gdOn && !htOn) ? 4 : 8,                     // grains per beat
    "2546ac": htOn ? 0.1 : gdt,                            // delay-time
    "6125ad": gd,                                          // pitch jitter
    "31da1f": Math.pow(2, st / 12),                        // base rate
    "037885": 2,
    "1a0dcc": rv ? -1 : 1,                                 // read direction
    "57318b": htOn ? 0 : 0.4 * gd,                         // window offset
    "462d94": 0.1 * ht,                                    // window width add
    "bd914f": ht,                                          // voice gain blend
    "7f5992": 0.8 * Math.pow(gd, 4),                       // pan spray
    "9ddbd3": rv ? 1 : 0,                                  // reverse toggle
    "5ad2ab": (rv || (gdOn && !htOn)) ? 1 : 0.5,           // read-wrap
    "5525ce": rv ? 0.1 : 0.005,                            // collision threshold
    "142358": rv ? 1 : 0,                                  // clock r8/r4
    "6d388b": htOn ? 0 : gd,                               // clock r16 blend
    "7a0f3c": 0.53125 + 0.4 * fl,                          // allpass-size
    "eca74c": htOn ? 0.7 : 0.83 + 0.2 * gd,                // reverb feedback
    "d494db": htOn ? 0.5 * gd : Math.min(1, Math.sqrt(1.25 * gd)), // reverb wet
  };
}

function buildGraph(Z, ir, opts) {
  const ctl = controls(opts);
  const nodes = ir.nodes;
  const cache = new Map();
  const histories = new Map();      // node id -> zen History
  const dataBlocks = new Map();
  const bps = opts.bpm / 60;

  // calls per defun, in a stable order: invocation = index.
  const callsOf = new Map();
  for (const [id, n] of Object.entries(nodes)) {
    if (n.op !== "zen.call") continue;
    const [src] = n.inputs["0"];
    if (!callsOf.has(src[0])) callsOf.set(src[0], []);
    callsOf.get(src[0]).push(id);
  }
  for (const list of callsOf.values()) list.sort();

  const num = (s) => {
    const v = Number(s);
    if (!Number.isFinite(v)) throw new Error(`not a number: ${s}`);
    return v;
  };
  const msgValue = (id) => {
    const m = ir.msgs[id];
    const key = id.slice(0, 6);
    if (m.param && key in ctl) return ctl[key];
    return num(m.value);
  };
  const isPrimary = (o) => o === "" || o === "Output" || o === "Output 1" || o === "output";

  function source(id, outlet) {
    if (ir.msgs[id]) return Z.float(msgValue(id));
    if (ir.ctl[id]) {
      if (ir.ctl[id].text.trim() === "* 60") return Z.float(4 * opts.sr * 60);
      throw new Error(`unhandled control object ${ir.ctl[id].text}`);
    }
    const n = nodes[id];
    if (!n) throw new Error(`unknown source ${id}`);
    if (n.op === "zen.history") return hist(id)();
    if (n.op === "zen.bpmToRate") {
      if (outlet === "bpm rate") return Z.float(bps);
      if (outlet === "start click") return Z.eq(Z.elapsed(), 0);
      throw new Error(`bpmToRate outlet ${outlet}`);
    }
    if (n.op === "zen.unpack") {
      const k = isPrimary(outlet) ? 0 : num(outlet.split(" ")[1]) - 1;
      const key = `${id}:${k}`;
      if (!cache.has(key)) cache.set(key, Z.nth(inlet(id, 0), k));
      return cache.get(key);
    }
    if (!isPrimary(outlet)) throw new Error(`${n.op} outlet ${outlet}`);
    if (!cache.has(id)) cache.set(id, build(id));
    return cache.get(id);
  }

  function hist(id) {
    if (!histories.has(id)) histories.set(id, Z.history());
    return histories.get(id);
  }

  // Inlet k: the wired source, else the object's text default (args[k-1]).
  function inlet(id, k, fallback) {
    const n = nodes[id];
    const srcs = n.inputs[String(k)];
    if (srcs && srcs.length) {
      if (srcs.length > 1) throw new Error(`fan-in on ${n.text} inlet ${k}`);
      return source(srcs[0][0], srcs[0][1]);
    }
    if (k >= 1 && k - 1 < n.args.length && !n.args[k - 1].startsWith("@")) {
      return num(n.args[k - 1]);
    }
    return fallback;
  }
  const inlets = (id, count) => Array.from({ length: count }, (_, k) => inlet(id, k));
  const maxInlet = (id) => {
    const n = nodes[id];
    const wired = Object.keys(n.inputs).map(Number);
    return Math.max(n.args.length, ...wired);
  };

  const binary = { "zen.*": "mult", "zen./": "div", "zen.>": "gt", "zen.<": "lt", "zen.<=": "lte",
                   "zen.=": "eq", "zen.and": "and", "zen.or": "or", "zen.pow": "pow", "zen.max": "max",
                   "zen.latch": "latch", "zen.delay": "delay" };
  const nary = { "zen.+": "add", "zen.-": "sub", "zen.seq": "s" };
  const unary = { "zen.!/": "reciprical", "zen.abs": "abs", "zen.floor": "floor", "zen.sin": "sin",
                  "zen.delta": "delta", "zen.rampToTrig": "rampToTrig", "zen.t60": "t60", "zen.sine": "sine",
                  "zen.mstosamps": "mstosamps", "zen.sampstoms": "sampstoms", "zen.dcblock": "dcblock" };

  function build(id) {
    const n = nodes[id];
    const op = n.op;
    if (binary[op]) return Z[binary[op]](...inlets(id, 2));
    if (nary[op]) {
      const ins = inlets(id, maxInlet(id) + 1).filter((x) => x !== undefined);
      return Z[nary[op]](...ins);
    }
    if (op === "zen.floor" && opts.exactWriter) {
      // Buffer write heads are floor(phasor * length). The phasor sums
      // 1/length in double, so phase * length lands just under the frame
      // count now and then and the head writes a frame twice and skips the
      // next one. Rounding to the frame (the head's intent; the eseq port
      // counts frames) removes that; --raw-writer restores it.
      const [src] = n.inputs["0"] || [];
      const m = src && nodes[src[0]];
      const ph = m && m.op === "zen.*" && Object.values(m.inputs).flat()
        .find(([sid]) => nodes[sid]?.op === "zen.phasor");
      if (ph) {
        const lenIn = Object.entries(m.inputs).find(([, v]) => v[0][0] !== ph[0])[0];
        return Z.wrap(Z.floor(Z.add(inlet(id, 0), 0.5)), 0, inlet(src[0], Number(lenIn)));
      }
    }
    if (unary[op]) return Z[unary[op]](inlet(id, 0));
    switch (op) {
      case "zen.!-": return Z.not_sub(inlet(id, 0), inlet(id, 1));
      case "zen.mix": return Z.mix(...inlets(id, 3));
      case "zen.wrap": return Z.wrap(...inlets(id, 3));
      case "zen.clamp": return Z.clamp(...inlets(id, 3));
      case "zen.scale": return Z.scale(...inlets(id, 5));
      case "zen.switch": return Z.zswitch(...inlets(id, 3));
      case "zen.triangle": return Z.triangle(inlet(id, 0), inlet(id, 1, 0.5));
      case "zen.round": return Z.round(inlet(id, 0), inlet(id, 1, 0), n.attrs.mode || "nearest");
      case "zen.noise": return opts.noise ? Z.noise() : Z.float(0);
      case "zen.elapsed": return Z.elapsed();
      case "zen.input": return Z.input(num(n.args[0]));
      case "zen.message": return inlet(id, 0);
      case "zen.filter.onepole": {
        // The BPM glide (onepole of bpmToRate, T60 1.5 s) starts from 0 in
        // zen, so the bar length runs off to millions of samples for the
        // first seconds. Settled tempo (the default) starts it at the tempo.
        const [src] = n.inputs["0"] || [];
        if (opts.settledTempo && src && nodes[src[0]]?.op === "zen.bpmToRate") return inlet(id, 0);
        return Z.onepole(...inlets(id, 2));
      }
      case "zen.filter.vactrol": return Z.vactrol(...inlets(id, 3));
      case "zen.filter.biquad": return Z.biquad(...inlets(id, 5));
      case "zen.phasor": return Z.phasor(inlet(id, 0), inlet(id, 1, 0));
      case "zen.accum":
        return Z.accum(inlet(id, 0), inlet(id, 1, 0), { min: num(n.args[1]), max: num(n.args[2]) });
      case "zen.data": {
        if (!dataBlocks.has(id)) {
          dataBlocks.set(id, Z.data(num(n.args[0]), num(n.args[1]), undefined, true,
                                    n.attrs.interpolation || "linear"));
        }
        return dataBlocks.get(id);
      }
      case "zen.peek": return Z.peek(inlet(id, 0), inlet(id, 1), inlet(id, 2), inlet(id, 3));
      case "zen.poke": return Z.poke(inlet(id, 0), inlet(id, 1), inlet(id, 2), inlet(id, 3));
      case "zen.nth": return Z.nth(inlet(id, 0), num(n.args[0] ?? 0));
      case "zen.argument": return Z.argument(num(n.args[0]), n.args[1]);
      case "zen.defun": {
        const size = (callsOf.get(id) || []).length;
        const bodies = [];
        // inlet 1 is the name (text arg 0); bodies are wired to inlets 2+.
        for (let k = 2; k <= maxInlet(id); k++) {
          const b = n.inputs[String(k)] ? inlet(id, k) : undefined;
          if (typeof b === "function") bodies.push(b);
        }
        const deps = functionHistories.get(id).map((h) => hist(h)(writeSource(h)));
        return Z.defun(n.args[0], size, ...bodies.map((b) => (deps.length ? Z.s(...deps, b) : b)));
      }
      case "zen.call": {
        const fn = inlet(id, 0);
        const invocation = callsOf.get(n.inputs["0"][0][0]).indexOf(id);
        const args = inlets(id, maxInlet(id) + 1).slice(1).filter((x) => x !== undefined);
        return Z.call(fn, invocation, ...args);
      }
      default:
        throw new Error(`unhandled zen op ${op} (${n.text})`);
    }
  }

  const writeSource = (h) => inlet(h, 0);

  // Function-local histories: those whose write input reaches one of the
  // function's arguments.
  const back = (id, seen, stopAtHistory) => {
    if (seen.has(id) || !nodes[id]) return seen;
    seen.add(id);
    if (stopAtHistory && nodes[id].op === "zen.history") return seen;
    for (const srcs of Object.values(nodes[id].inputs)) for (const [s] of srcs) back(s, seen, true);
    return seen;
  };
  const functionHistories = new Map();
  const claimed = new Set();
  const allHistories = Object.keys(nodes).filter((id) => nodes[id].op === "zen.history");
  for (const [id, n] of Object.entries(nodes)) {
    if (n.op !== "zen.defun") continue;
    const reach = new Set();
    for (const [k, srcs] of Object.entries(n.inputs)) {
      if (k === "0" || k === "1") continue;
      for (const [s] of srcs) back(s, reach, true);
    }
    const args = new Set([...reach].filter((x) => nodes[x].op === "zen.argument"));
    const mine = allHistories.filter((h) => reach.has(h) && [...back(h, new Set(), false)]
      .some((x) => x !== h && args.has(x)));
    mine.forEach((h) => claimed.add(h));
    functionHistories.set(id, mine);
  }

  const outputsId = Object.keys(nodes).find((id) => nodes[id].op === "zen.outputs");
  // --probe A,B: render two internal nodes (id prefixes) instead of L/R.
  const probe = (prefix) => {
    const id = Object.keys(nodes).find((k) => k.startsWith(prefix));
    if (!id) throw new Error(`no node ${prefix}`);
    return source(id, "Output 1");
  };
  const outs = opts.probe
    ? opts.probe.split(",").map((p, k) => Z.output(Z.s(inlet(outputsId, 0), inlet(outputsId, 1), probe(p)), k))
    : [Z.output(inlet(outputsId, 0), 0), Z.output(inlet(outputsId, 1), 1)];
  const mainDeps = allHistories.filter((h) => !claimed.has(h)).map((h) => hist(h)(writeSource(h)));
  return { root: Z.s(...mainDeps, Z.s(...outs)), mainHistories: allHistories.length - claimed.size, claimed: claimed.size };
}

// zen() from zen.ts, with the context's sample rate set before generation.
function compileGraph(Z, root, sr) {
  const context = new Z.Context(Z.Target.C);
  context.sampleRate = sr;
  const out = root(context);
  let numberOfOutputs = 1;
  if (out.outputs !== undefined && out.outputs + 1 > numberOfOutputs) numberOfOutputs = out.outputs + 1;
  return {
    code: " " + out.code, context, variable: out.variable, variables: out.variables || [],
    histories: out.histories || [], numberOfInputs: 2 + 1, numberOfOutputs, params: out.params || [],
    functions: Array.from(new Set(out.functions || [])), functionArguments: [],
  };
}

function cSource(Z, graph, opts) {
  let c = Z.generateWASM(graph);
  c = c.replace("#include <emscripten.h>", "#define EMSCRIPTEN_KEEPALIVE\n#include <stdio.h>");
  if (c.includes("@beginMessage")) throw new Error("unexpected zen.message code in C output");
  let init = "";
  for (const block of graph.context.memory.blocksInUse) {
    if (block.initData === undefined) continue;
    const idx = block._idx === undefined ? block.idx : block._idx;
    block.initData.forEach((v, i) => { if (v !== 0) init += `  memory[${idx} + ${i}] = ${v};\n`; });
  }
  c += `
static void init_memory(void) {
${init}}

int main(int argc, char **argv) {
  if (argc < 4) { fprintf(stderr, "usage: in.f32 out.f32 seed\\n"); return 2; }
  FILE *fi = fopen(argv[1], "rb"); FILE *fo = fopen(argv[2], "wb");
  if (!fi || !fo) { perror("open"); return 1; }
  srand((unsigned)atoi(argv[3]));
  init_memory();
  initSineTable();
  float in[BLOCK_SIZE * ${graph.numberOfInputs}];
  float out[BLOCK_SIZE * ${graph.numberOfOutputs}];
  float frame[BLOCK_SIZE * 2];
  for (;;) {
    size_t got = fread(frame, sizeof(float) * 2, BLOCK_SIZE, fi);
    if (got == 0) break;
    for (int j = 0; j < BLOCK_SIZE * ${graph.numberOfInputs}; j++) in[j] = 0;
    for (size_t j = 0; j < got; j++) { in[j] = frame[2 * j]; in[BLOCK_SIZE + j] = frame[2 * j + 1]; }
    process(in, out);
    for (size_t j = 0; j < got; j++) { frame[2 * j] = out[j]; frame[2 * j + 1] = out[BLOCK_SIZE + j]; }
    fwrite(frame, sizeof(float) * 2, got, fo);
  }
  fclose(fi); fclose(fo);
  return 0;
}
`;
  return c;
}

async function main() {
  const opts = parseArgs(process.argv);
  const ir = JSON.parse(fs.readFileSync(opts.ir, "utf8"));
  const Z = await loadZen();
  const { root, mainHistories, claimed } = buildGraph(Z, ir, opts);
  const graph = compileGraph(Z, root, opts.sr);
  const c = cSource(Z, graph, opts);
  const tag = `ht-${process.pid}`;
  const cPath = opts.emitC || path.join(CACHE, `${tag}.c`);
  fs.writeFileSync(cPath, c);
  const bin = path.join(CACHE, tag);
  execFileSync("cc", ["-O2", "-ffp-contract=off", "-w", cPath, "-o", bin, "-lm"], { stdio: "inherit" });
  if (opts.in && opts.out) {
    execFileSync(bin, [opts.in, opts.out, String(opts.seed)], { stdio: "inherit" });
  }
  fs.rmSync(bin, { force: true });
  if (!opts.emitC) fs.rmSync(cPath, { force: true });
  process.stderr.write(`zen halftime: ${Object.keys(ir.nodes).length} nodes, ${mainHistories} main + ${claimed} ` +
    `function-local histories, ${graph.context.memory.size} memory cells, ` +
    `${graph.functions.length} functions\n`);
}

main().catch((e) => { console.error(e); process.exit(1); });
