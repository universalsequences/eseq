#!/usr/bin/env python3
"""Flatten the zp-shield `halftime` zen graph into a JSON IR for render.mjs.

The zequencer project JSON nests the graph in 39 subpatches. This resolves
every INLETn/OUTLETn through subpatch boundaries (the same walk as
.local/spores-research/zen/load.py, which produced the SSA listing in
zen-halftime-extract.md Appendix A) and writes one record per zen.* node:

  nodes[id] = {op, args, attrs, path, inputs: {inlet: [[src, outlet], ...]}}
  msgs[id]  = {value, param, name}          message boxes feeding zen inlets
  ctl[id]   = {text}                        control-rate objects feeding zen

Usage: extract_ir.py [PROJECT_JSON] [-o OUT]
Default project: ~/code/zp-shield/QmRpHtqrpJEjuZXG57iayfHYkpkCYP6HgKGPcUHXiPW265
"""
import argparse
import collections
import json
import os

DEFAULT_PROJECT = os.path.expanduser(
    "~/code/zp-shield/QmRpHtqrpJEjuZXG57iayfHYkpkCYP6HgKGPcUHXiPW265")


def flatten(project, patch_name="halftime"):
    d = json.load(open(project))
    ic = d["inletConnections"]
    root = d["subSequences"][0]["zobjects"]["zObjects"]

    def find(objs, name):
        for o in objs:
            e = o.get("effect")
            if o.get("text", "").startswith("subpatch") and isinstance(e, dict):
                if o["text"].strip() == "subpatch " + name:
                    return o
                r = find(e.get("zObjects", []), name)
                if r:
                    return r
        return None

    top = find(root, patch_name)
    if top is None:
        raise SystemExit(f"subpatch {patch_name!r} not found")
    patches, nodes = {}, {}

    def walk(o, parent, path):
        e = o["effect"]
        pid = e["id"]
        name = o["text"].split(" ", 1)[1].strip()
        p = dict(id=pid, name=name, parent=parent, path=path + [name], msgs=[])
        patches[pid] = p
        for c in e.get("zObjects", []):
            t = c.get("text", "")
            if t.startswith("subpatch") and isinstance(c.get("effect"), dict):
                walk(c, pid, p["path"])
            elif t.startswith("comment"):
                continue
            else:
                nodes[c["id"]] = dict(kind="obj", text=t, attrs=c.get("attributes") or {}, patch=pid)
        for m in e.get("zMessages", []):
            n = dict(kind="msg", m=m, patch=pid)
            if "inletNumber" in m:
                n["kind"], n["num"] = "inlet", m["inletNumber"]
            elif "outletNumber" in m:
                n["kind"], n["num"] = "outlet", m["outletNumber"]
            nodes[m["id"]] = n
            p["msgs"].append(m["id"])

    walk(top, None, [])
    edges = []
    for pid in patches:
        for k, srcs in ic.get(pid, {}).items():
            inl, _, dst = k.rpartition(".")
            for s in srcs:
                edges.append((pid, s[0], s[1], dst, inl))
    bydst = collections.defaultdict(list)
    for e in edges:
        bydst[(e[0], e[3])].append(e)

    inputs = collections.defaultdict(lambda: collections.defaultdict(list))

    def add_dst(pid, dst, inl, srcs):
        if dst in patches and patches[dst]["parent"] == pid:
            k = int(inl.split()[-1])
            for i in patches[dst]["msgs"]:
                if nodes[i]["kind"] == "inlet" and nodes[i]["num"] == k:
                    for e in edges:
                        if e[0] == dst and e[1] == i:
                            add_dst(dst, e[3], e[4], srcs)
            return
        n = nodes.get(dst)
        if n and n["kind"] == "outlet":
            par = patches[pid]["parent"]
            if par is None:
                inputs["EXT_OUT%d" % n["num"]][""] += srcs
                return
            for e in edges:
                if e[0] == par and e[1] == pid and e[2] == "Output %d" % n["num"]:
                    add_dst(par, e[3], e[4], srcs)
            return
        inputs[dst][inl] += srcs

    for pid, src, outlet, dst, inl in edges:
        n = nodes.get(src)
        if (src in patches and patches[src]["parent"] == pid) or (n and n["kind"] == "inlet"):
            continue  # handled when resolving real sources
        add_dst(pid, dst, inl, [(src, outlet)])
    return patches, nodes, inputs


def inlet_index(name):
    if name in ("", "Input", "input"):
        return 0
    return int(name)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("project", nargs="?", default=DEFAULT_PROJECT)
    ap.add_argument("-o", "--out", default=os.path.join(
        os.path.dirname(os.path.abspath(__file__)), "halftime-ir.json"))
    a = ap.parse_args()
    patches, nodes, inputs = flatten(a.project)

    def path(nid):
        return "/".join(patches[nodes[nid]["patch"]]["path"][1:]) or "halftime"

    ir = {"source": os.path.basename(a.project), "nodes": {}, "msgs": {}, "ctl": {}}
    for nid, n in nodes.items():
        if n["kind"] != "obj" or not n["text"].startswith("zen."):
            continue
        toks = n["text"].split()
        ins = {}
        for inl, srcs in inputs[nid].items():
            idx = inlet_index(inl)
            ins.setdefault(str(idx), []).extend([list(s) for s in srcs])
            for s, _ in srcs:
                sn = nodes.get(s)
                if sn and sn["kind"] == "msg":
                    m = sn["m"]
                    attrs = m.get("attributes") or {}
                    ir["msgs"][s] = {
                        "value": m.get("text"),
                        "param": bool(attrs.get("zen param")),
                        "name": attrs.get("scripting name"),
                        "path": path(s),
                    }
                elif sn and sn["kind"] == "obj" and not sn["text"].startswith("zen."):
                    ir["ctl"][s] = {"text": sn["text"]}
        attrs = {k: v for k, v in n["attrs"].items()
                 if k in ("interpolation", "mode", "scripting name")}
        ir["nodes"][nid] = {"op": toks[0], "args": toks[1:], "text": n["text"],
                            "attrs": attrs, "path": path(nid), "inputs": ins}
    json.dump(ir, open(a.out, "w"), indent=1, sort_keys=True)
    print(f"wrote {a.out}: {len(ir['nodes'])} zen nodes, {len(ir['msgs'])} messages, "
          f"{len(ir['ctl'])} control objects")


if __name__ == "__main__":
    main()
