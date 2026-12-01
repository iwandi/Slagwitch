// The nav module's kernels (spec 15 C1):
//   nav_build      a grid map's navmesh: walkable cells merged greedily into rectangles of one
//                  cost (convex polygons), a link each way between polygons sharing an edge (the
//                  shared segment is the portal), the polygon of every cell, every polygon's area
//   nav_find_path  one path query for the host: the jobs' A* and string pulling (nav_lib.slang)
//                  over the mesh as kernel inputs, every corner
import fabric;
import schema;
import kernel;
import nav_lib;

// cost: per cell (row-major), < 0 blocked. The NavMesh record's blob ids are the host's (it
// stores the blobs); `rects` holds every polygon's cells (x0, row0, x1, row1), exclusive ends.
// The cell table and the rectangles are flat (random access); polygons and links grow in chunks.
[Kernel("nav_build")]
uint nav_build(NavGrid g, In<float> cost, Out<NavMesh> mesh, Out<NavPoly> polys, Out<NavLink> links, Flat<NavCell> cells, Out<float> areas,
               Flat<uint4> rects)
{
    uint w = g.w, h = g.h;
    if (cost.count() != w * h)
        return NAV_ERR_GRID;
    if (!cells.resize(w * h))
        return 0u;
    // the cell table: flat (random access)
    Flat<NavCell> C = cells;
    for (uint i = 0u; i < w * h; ++i)
        C[i] = { NAV_NONE };
    float2 origin = float2(-0.5 * float(w) * g.cell, -0.5 * float(h) * g.cell);
    float s = g.cell;
    for (uint r = 0u; r < h; ++r)
    {
        for (uint x = 0u; x < w; ++x)
        {
            float c = cost[r * w + x];
            if (c < 0.0 || C[r * w + x].poly != NAV_NONE)
                continue;
            // grow right, then down while the whole row segment matches
            uint x1 = x + 1u;
            while (x1 < w && cost[r * w + x1] == c && C[r * w + x1].poly == NAV_NONE)
                x1 += 1u;
            uint r1 = r + 1u;
            while (r1 < h)
            {
                bool same = true;
                for (uint xx = x; xx < x1 && same; ++xx)
                    same = cost[r1 * w + xx] == c && C[r1 * w + xx].poly == NAV_NONE;
                if (!same)
                    break;
                r1 += 1u;
            }
            uint id = rects.push(uint4(x, r, x1, r1));
            for (uint rr = r; rr < r1; ++rr)
                for (uint xx = x; xx < x1; ++xx)
                    C[rr * w + xx] = { id };
            NavPoly p;
            p.rect = float4(origin.x + float(x) * s, origin.y + float(r) * s, origin.x + float(x1) * s, origin.y + float(r1) * s);
            p.cost = c;
            p.first = 0u;
            p.count = 0u;
            p.crowd = 0;
            polys.push(p);
            areas.push((p.rect.z - p.rect.x) * (p.rect.w - p.rect.y));
        }
    }
    uint n = polys.count();
    if (n > NAV_MAX_POLYS)
        return NAV_ERR_POLYS;
    if (!polys.ok() || !rects.ok())
        return 0u;
    // links: rectangles sharing an edge
    View<NavPoly> PV = polys.view();
    Flat<uint4> RV = rects;
    for (uint i = 0u; i < n; ++i)
    {
        NavPoly p = PV[i];
        p.first = links.count();
        uint4 a = RV[i];
        for (uint j = 0u; j < n; ++j)
        {
            if (i == j)
                continue;
            uint4 b = RV[j];
            uint lo_r = max(a.y, b.y), hi_r = min(a.w, b.w);
            uint lo_x = max(a.x, b.x), hi_x = min(a.z, b.z);
            NavLink l;
            l.to = j;
            if ((a.z == b.x || b.z == a.x) && lo_r < hi_r)
            {
                float ex = origin.x + float(a.z == b.x ? a.z : a.x) * s;
                l.a = float2(ex, origin.y + float(lo_r) * s);
                l.b = float2(ex, origin.y + float(hi_r) * s);
                links.push(l);
            }
            else if ((a.w == b.y || b.w == a.y) && lo_x < hi_x)
            {
                float ez = origin.y + float(a.w == b.y ? a.w : a.y) * s;
                l.a = float2(origin.x + float(lo_x) * s, ez);
                l.b = float2(origin.x + float(hi_x) * s, ez);
                links.push(l);
            }
        }
        p.count = links.count() - p.first;
        PV[i] = p;
    }
    NavMesh m;
    m.polys = 0u;
    m.links = 0u;
    m.cells = 0u;
    m.poly_count = n;
    m.w = w;
    m.h = h;
    m.cell = g.cell;
    m.origin = origin;
    mesh.push(m);
    return 0u;
}

// The mesh as kernel inputs; `loads` per polygon (empty: no crowd).
struct InNav : INavSource
{
    In<NavPoly> polys;
    In<NavLink> links;
    In<NavCell> cells;
    In<float> loads;
    uint cell(uint i) { return cells[i].poly; }
    NavPoly poly(uint i) { return polys[i]; }
    NavLink link(uint i) { return links[i]; }
    float load(uint i, NavPoly p) { return i < loads.count() ? loads[i] : 0.0; }
};

struct OutCorners : INavCorners
{
    Out<float2> o;
    uint count() { return o.count(); }
    bool full() { return false; }
    float2 last() { return o[o.count() - 1u]; }
    [mutating] void add(float2 p) { o.push(p); }
};

public struct NavQuery
{
    float2 start;
    float2 goal;
    float radius;
};

// The corners after `start`, ending at the goal; none: no path (or start / goal off the mesh).
[Kernel("nav_find_path")]
void nav_find_path(NavQuery q, NavMesh m, In<NavPoly> polys, In<NavLink> links, In<NavCell> cells, In<float> loads, Out<float2> corners)
{
    InNav src = { polys, links, cells, loads };
    uint s = nav_locate(m, src, q.start), g = nav_locate(m, src, q.goal);
    if (s == NAV_NONE || g == NAV_NONE)
        return;
    NavSearch search;
    uint k = search.astar(m, src, s, g, q.start, q.goal);
    if (k == NAV_NONE)
        return;
    OutCorners c = { corners };
    search.funnel(c, src, k, q.start, q.goal, q.radius);
}
