#include "avenger.h"
#include <config.h>
#include <gvc/gvc.h>
#include <gvc/gvplugin.h>
#include <math.h>
#include <stdio.h>

extern gvplugin_library_t gvplugin_dot_layout_LTX_library;
static const lt_symlist_t builtins[] = {
    {"gvplugin_dot_layout_LTX_library", &gvplugin_dot_layout_LTX_library}, {NULL, NULL}};

typedef struct {
    av_bytes id;
    Agnode_t *node;
} Entry;

static int compare(const void *a, const void *b) {
    av_bytes x = ((const Entry *)a)->id, y = ((const Entry *)b)->id;
    if (x.size != y.size)
        return x.size < y.size ? -1 : 1;
    return x.size ? memcmp(x.data, y.data, x.size) : 0;
}

// Keep the nodes in partition order. Sort a separate index for parent lookups.
// Graphviz sees generated names, so IDs can contain arbitrary UTF-8, including NUL.
static const char *populate(Agraph_t *graph, const av_array *ids, const av_array *parents,
                            Agnode_t **nodes) {
    uint32_t n = ids->length;
    Entry *index = calloc(n, sizeof(Entry));
    if (!index)
        return "Cannot allocate the node index";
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
        index[i] = (Entry){av_bytes_at(ids, i), nodes[i]};
    }
    qsort(index, n, sizeof(Entry), compare);
    for (uint32_t i = 1; i < n; ++i)
        if (!compare(index + i - 1, index + i))
            return "Duplicate node ID";
    const uint32_t *offsets = av_offsets(parents);
    for (uint32_t i = 0; i < n; ++i) {
        if (av_is_null(parents, i))
            continue;
        for (uint32_t j = offsets[i]; j < offsets[i + 1]; ++j) {
            Entry key = {av_bytes_at(av_child(parents, 0), j), NULL};
            Entry *parent = bsearch(&key, index, n, sizeof(Entry), compare);
            if (!parent)
                return "Unknown parent ID";
            if (!agedge(graph, parent->node, nodes[i], NULL, 1))
                return "Cannot create an edge";
        }
    }
    return NULL;
}

static av_reply *dot_layout(const av_request *r) {
    const av_array *ids = r->inputs[0], *parents = r->inputs[1];
    const av_array *values = av_child(parents, 0);
    if (r->rows > 5000)
        return av_error("Expected at most 5000 nodes");
    if (values->length > 10000)
        return av_error("Expected at most 10000 edges");
    if (ids->null_count || values->null_count)
        return av_error("Null node or parent ID");
    av_array *out = av_new_struct(r->rows, 2);
    if (!out || !(out->children[0] = av_new_f64(r->rows)) ||
        !(out->children[1] = av_new_f64(r->rows)))
        return NULL;
    if (!r->rows)
        return av_result(out);
    Agnode_t **nodes = calloc(r->rows, sizeof(*nodes));
    if (!nodes)
        return NULL;
    GVC_t *ctx = gvContextPlugins(builtins, 0);
    if (!ctx)
        return av_error("Cannot initialize Graphviz");
    Agraph_t *g = agopen("G", Agdirected, NULL);
    const char *error = g ? populate(g, ids, parents, nodes) : "Cannot create the graph";
    if (!error) {
        if (gvLayout(ctx, g, "dot") != 0) {
            error = "Graphviz dot layout failed";
        } else {
            for (uint32_t i = 0; i < r->rows; ++i) {
                pointf pos = ND_coord(nodes[i]);
                if (!isfinite(pos.x) || !isfinite(pos.y)) {
                    error = "Graphviz returned a nonfinite position";
                    break;
                }
                av_f64(out->children[0])[i] = pos.x;
                av_f64(out->children[1])[i] = pos.y;
            }
            gvFreeLayout(ctx, g);
        }
    }
    if (g)
        agclose(g);
    gvFreeContext(ctx);
    return error ? av_error(error) : av_result(out);
}

AV_FUNCTION(dot_layout, Window, AV_STRUCT(AV_FIELD("x", "Float64"), AV_FIELD("y", "Float64")),
            AV_COLUMN("String"), AV_COLUMN(AV_LIST("String")));
