// LiveGraph is a C11 struct with _Atomic members, so the C++ adapter reaches
// the two fields it needs through this C shim.
#include "graph_engine.h"

// The C++ adapter redeclares NodeVTable as six pointers; fail the build if the
// real one ever grows.
_Static_assert(sizeof(NodeVTable) == 6 * sizeof(void *),
               "update NodeVTable mirror in engine_audiograph.cpp");

int bench_audiograph_dac(LiveGraph *lg) { return lg->dac_node_id; }
int bench_audiograph_node_count(LiveGraph *lg) { return lg->node_count; }
int bench_audiograph_order_count(LiveGraph *lg) { return lg->sched.order_count; }
int bench_audiograph_total_jobs(LiveGraph *lg) { return lg->sched.cached_total_jobs; }
