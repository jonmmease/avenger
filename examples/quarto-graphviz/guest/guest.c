#include "gen/graph.h"
#include <stdlib.h>
#include <string.h>
#include <config.h>
#include <gvc/gvc.h>
#include <gvc/gvplugin.h>
#include <math.h>
#include <stdio.h>

extern gvplugin_library_t gvplugin_dot_layout_LTX_library;
static const lt_symlist_t builtins[] = {
    {"gvplugin_dot_layout_LTX_library", &gvplugin_dot_layout_LTX_library}, {NULL, NULL}};

typedef struct {
    graph_string_t id;
    Agnode_t *node;
} Entry;

static int compare(const void *a, const void *b) {
    graph_string_t x = ((const Entry *)a)->id, y = ((const Entry *)b)->id;
    if (x.len != y.len)
        return x.len < y.len ? -1 : 1;
    return x.len ? memcmp(x.ptr, y.ptr, x.len) : 0;
}

// Keep the nodes in partition order. Sort a separate index for parent lookups.
// Graphviz sees generated names, so IDs can contain arbitrary UTF-8, including NUL.
static const char *populate(Agraph_t *graph, const graph_list_string_t *ids,
                            const graph_list_list_string_t *parents, Agnode_t **nodes,
                            Entry *index) {
    uint32_t n = ids->len;
    if (!agattr(graph, AGNODE, "shape", "box") || !agattr(graph, AGNODE, "label", "") ||
        !agattr(graph, AGNODE, "width", "0.75") || !agattr(graph, AGNODE, "height", "0.5") ||
        !agattr(graph, AGNODE, "fixedsize", "true"))
        return "Cannot set node attributes";
    for (uint32_t i = 0; i < n; ++i) {
        char name[24];
        snprintf(name, sizeof name, "n%u", i);
        nodes[i] = agnode(graph, name, 1);
        if (!nodes[i])
            return "Cannot create a node";
        index[i] = (Entry){ids->ptr[i], nodes[i]};
    }
    qsort(index, n, sizeof(Entry), compare);
    for (uint32_t i = 1; i < n; ++i)
        if (!compare(index + i - 1, index + i))
            return "Duplicate node ID";
    for (uint32_t i = 0; i < n; ++i) {
        graph_list_string_t list = parents->ptr[i];
        for (uint32_t j = 0; j < list.len; ++j) {
            Entry key = {list.ptr[j], NULL};
            Entry *parent = bsearch(&key, index, n, sizeof(Entry), compare);
            if (!parent)
                return "Unknown parent ID";
            if (!agedge(graph, parent->node, nodes[i], NULL, 1))
                return "Cannot create an edge";
        }
    }
    return NULL;
}

bool exports_avenger_graph_layout_dot_layout(graph_list_string_t *ids,
                                             graph_list_list_string_t *parents,
                                             exports_avenger_graph_layout_positions_t *out,
                                             graph_string_t *err) {
    size_t n = ids->len;
    const char *error = NULL;
    GVC_t *ctx = NULL;
    Agraph_t *g = NULL;
    Agnode_t **nodes = NULL;
    Entry *index = NULL;
    *out = (exports_avenger_graph_layout_positions_t){0};
    if (n != parents->len)
        error = "Mismatched lengths";
    else if (n > 5000)
        error = "Expected at most 5000 nodes";
    size_t edges = 0;
    for (size_t i = 0; !error && i < n; i++) {
        if (parents->ptr[i].len > 10000 - edges)
            error = "Expected at most 10000 edges";
        else
            edges += parents->ptr[i].len;
    }
    if (error || !n)
        goto done;
    nodes = calloc(n, sizeof(*nodes));
    index = calloc(n, sizeof(*index));
    out->x = (graph_list_f64_t){calloc(n, sizeof(double)), n};
    out->y = (graph_list_f64_t){calloc(n, sizeof(double)), n};
    if (!nodes || !index || !out->x.ptr || !out->y.ptr) {
        error = "Allocation failed";
        goto done;
    }
    ctx = gvContextPlugins(builtins, 0);
    if (!ctx) {
        error = "Cannot initialize Graphviz";
        goto done;
    }
    g = agopen("G", Agdirected, NULL);
    if (!g) {
        error = "Cannot create graph";
        goto done;
    }
    error = populate(g, ids, parents, nodes, index);
    if (error)
        goto done;
    if (gvLayout(ctx, g, "dot") != 0) {
        error = "Layout failed";
        goto done;
    }
    for (size_t i = 0; i < n; i++) {
        pointf pos = ND_coord(nodes[i]);
        if (!isfinite(pos.x) || !isfinite(pos.y)) {
            error = "Nonfinite position";
            break;
        }
        out->x.ptr[i] = pos.x;
        out->y.ptr[i] = pos.y;
    }
    gvFreeLayout(ctx, g);
done:
    if (g)
        agclose(g);
    if (ctx)
        gvFreeContext(ctx);
    free(nodes);
    free(index);
    graph_list_string_free(ids);
    graph_list_list_string_free(parents);
    if (error) {
        free(out->x.ptr);
        free(out->y.ptr);
        graph_string_dup(err, error);
        return false;
    }
    return true;
}
