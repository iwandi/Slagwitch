// The nav module's algorithms (spec 13 §4, spec 15 C1), shared by the jobs (nav.slang: meshes in
// asset blobs, crowd loads through lookups) and the kernels (nav_kernels.slang: meshes as kernel
// inputs). A* over the navmesh polygons with crowd costs, the portal corridor shrunk by the
// agent's radius, string pulling. Generic over where the mesh comes from (INavSource) and where
// the corners go (INavCorners).
module nav_lib;
import fabric;
import schema;

public static const uint NAV_MAX_POLYS = 1024u;
public static const uint NAV_HEAP = 4096u;
public static const uint NAV_NONE = 0xFFFFFFFFu;
public static const float NAV_CROWD_K = 2.0;
public static const uint NAV_PATH_MAX = 8u;

public static const uint NAV_MOVING = 0u;
public static const uint NAV_NO_PATH = 1u;
public static const uint NAV_ARRIVED = 2u;

// The polygon of every grid cell (NAV_NONE: blocked).
public interface INavCells
{
    uint cell(uint i);
}

// A navmesh: polygons, links, cells and the crowd load on polygon i.
public interface INavSource : INavCells
{
    NavPoly poly(uint i);
    NavLink link(uint i);
    float load(uint i, NavPoly p);
}

// Where string pulling writes its corners.
public interface INavCorners
{
    uint count();
    bool full();
    float2 last();
    [mutating] void add(float2 p);
}

public float nav_tri2(float2 a, float2 b, float2 c) { return (c.x - a.x) * (b.y - a.y) - (b.x - a.x) * (c.y - a.y); }

// Where to cross portal a-b coming from `from` toward `goal`: where the straight line crosses
// it, else the endpoint with the shorter detour.
public float2 nav_cross(float2 a, float2 b, float2 from, float2 goal)
{
    float2 d = b - a, e = goal - from;
    float den = d.x * e.y - d.y * e.x;
    if (abs(den) > 1e-9)
    {
        float2 w = from - a;
        float t = (w.x * e.y - w.y * e.x) / den;
        float u = (w.x * d.y - w.y * d.x) / den;
        if (t >= 0.0 && t <= 1.0 && u >= 0.0 && u <= 1.0)
            return a + d * t;
    }
    return distance(from, a) + distance(a, goal) <= distance(from, b) + distance(b, goal) ? a : b;
}

public uint nav_locate<S : INavCells>(NavMesh m, S cells, float2 p)
{
    float fx = floor((p.x - m.origin.x) / m.cell);
    float fr = floor((p.y - m.origin.y) / m.cell);
    if (fx < 0.0 || fr < 0.0 || fx >= float(m.w) || fr >= float(m.h))
        return NAV_NONE;
    return cells.cell(uint(fr) * m.w + uint(fx));
}

// (k, p) before (k2, p2): lower cost first, then the lower polygon.
public bool nav_before(float k, uint p, float k2, uint p2) { return k < k2 || (k == k2 && p < p2); }

// An agent pushed into a blocked cell starts from the nearest point of a walkable neighbor cell.
public float2 nav_unstick<S : INavCells>(NavMesh m, S cells, float2 p, float radius)
{
    float best = 1e30;
    float2 out = p;
    int cx = int(floor((p.x - m.origin.x) / m.cell)), cr = int(floor((p.y - m.origin.y) / m.cell));
    for (int dr = -1; dr <= 1; ++dr)
    {
        for (int dx = -1; dx <= 1; ++dx)
        {
            int x = cx + dx, r = cr + dr;
            if (x < 0 || r < 0 || x >= int(m.w) || r >= int(m.h) || cells.cell(uint(r) * m.w + uint(x)) == NAV_NONE)
                continue;
            float2 lo = m.origin + float2(float(x), float(r)) * m.cell;
            float inset = min(radius, 0.45 * m.cell);
            float2 q = clamp(p, lo + inset, lo + m.cell - inset);
            float d = distance(p, q);
            if (d < best)
            {
                best = d;
                out = q;
            }
        }
    }
    return out;
}

// A min-heap of (cost estimate, polygon) with lazy deletion.
public struct NavHeap
{
    uint node[NAV_HEAP];
    float key[NAV_HEAP];
    public uint n;

    [mutating] public void push(float k, uint p)
    {
        if (n >= NAV_HEAP)
            return;
        uint i = n;
        n += 1u;
        while (i > 0u)
        {
            uint up = (i - 1u) >> 1;
            if (!nav_before(k, p, key[up], node[up]))
                break;
            node[i] = node[up];
            key[i] = key[up];
            i = up;
        }
        node[i] = p;
        key[i] = k;
    }

    [mutating] public uint pop()
    {
        uint top = node[0];
        n -= 1u;
        uint p = node[n];
        float k = key[n];
        uint i = 0u;
        while (true)
        {
            uint c = 2u * i + 1u;
            if (c >= n)
                break;
            if (c + 1u < n && nav_before(key[c + 1u], node[c + 1u], key[c], node[c]))
                c += 1u;
            if (!nav_before(key[c], node[c], k, p))
                break;
            node[i] = node[c];
            key[i] = key[c];
            i = c;
        }
        node[i] = p;
        key[i] = k;
        return top;
    }
};

// The search state of one plan.
public struct NavSearch
{
    float cost[NAV_MAX_POLYS];
    float2 entry[NAV_MAX_POLYS];
    uint parent[NAV_MAX_POLYS];
    uint via[NAV_MAX_POLYS];
    uint closed[NAV_MAX_POLYS];
    uint chain[NAV_MAX_POLYS];       // links of the corridor, start to goal
    float2 pl[NAV_MAX_POLYS + 2u];    // portals (left, right): the start, the corridor's, the goal
    float2 pr[NAV_MAX_POLYS + 2u];
    NavHeap heap;

    // A* from polygon s to g; the corridor's link count (NAV_NONE: no path).
    [mutating] public uint astar<S : INavSource>(NavMesh m, S src, uint s, uint g, float2 start, float2 goal)
    {
        uint n = min(m.poly_count, NAV_MAX_POLYS);
        for (uint i = 0u; i < n; ++i)
        {
            cost[i] = 1e30;
            closed[i] = 0u;
        }
        heap.n = 0u;
        cost[s] = 0.0;
        entry[s] = start;
        parent[s] = NAV_NONE;
        heap.push(distance(start, goal), s);
        while (heap.n > 0u)
        {
            uint p = heap.pop();
            if (closed[p] != 0u)
                continue;
            closed[p] = 1u;
            if (p == g)
                break;
            NavPoly pp = src.poly(p);
            for (uint li = pp.first; li < pp.first + pp.count; ++li)
            {
                NavLink l = src.link(li);
                uint t = l.to;
                if (t >= n || closed[t] != 0u)
                    continue;
                float2 x = nav_cross(l.a, l.b, entry[p], goal);
                NavPoly tp = src.poly(t);
                float area = max((tp.rect.z - tp.rect.x) * (tp.rect.w - tp.rect.y), 1e-6);
                float load = src.load(t, tp);
                float cst = cost[p] + distance(entry[p], x) * pp.cost * (1.0 + NAV_CROWD_K * load / area);
                if (cst < cost[t])
                {
                    cost[t] = cst;
                    entry[t] = x;
                    parent[t] = p;
                    via[t] = li;
                    heap.push(cst + distance(x, goal), t);
                }
            }
        }
        if (closed[g] == 0u)
            return NAV_NONE;
        // the corridor backwards, then reversed
        uint k = 0u;
        for (uint p = g; p != s && k < NAV_MAX_POLYS; p = parent[p])
        {
            chain[k] = via[p];
            k += 1u;
        }
        for (uint i = 0u; i < k / 2u; ++i)
        {
            uint tmp = chain[i];
            chain[i] = chain[k - 1u - i];
            chain[k - 1u - i] = tmp;
        }
        return k;
    }

    // String pulling through the corridor's portals (simple stupid funnel) into `path` until it
    // is full. True: the corners end at the goal (complete).
    [mutating] public bool funnel<S : INavSource, C : INavCorners>(inout C path, S src, uint k, float2 start, float2 goal, float radius)
    {
        pl[0] = start;
        pr[0] = start;
        float2 from = start;
        for (uint i = 0u; i < k; ++i)
        {
            NavLink l = src.link(chain[i]);
            float2 a = l.a, b = l.b;
            float len = distance(a, b);
            if (len > 2.0 * radius)
            {
                float2 d = (b - a) * (radius / len);
                a += d;
                b -= d;
            }
            else
            {
                a = 0.5 * (a + b);
                b = a;
            }
            bool keep = nav_tri2(from, a, b) > 0.0;
            pl[i + 1u] = keep ? a : b;
            pr[i + 1u] = keep ? b : a;
            from = 0.5 * (a + b);
        }
        pl[k + 1u] = goal;
        pr[k + 1u] = goal;
        uint total = k + 2u;
        float2 apex = start, left = start, right = start;
        uint li = 0u, ri = 0u;
        uint i = 1u;
        while (i < total && !path.full())
        {
            float2 l = pl[i], r = pr[i];
            if (nav_tri2(apex, right, r) <= 0.0)
            {
                if (all(apex == right) || nav_tri2(apex, left, r) > 0.0)
                {
                    right = r;
                    ri = i;
                }
                else
                {
                    path.add(left);
                    apex = left;
                    right = apex;
                    ri = li;
                    i = li + 1u;
                    continue;
                }
            }
            if (nav_tri2(apex, left, l) >= 0.0)
            {
                if (all(apex == left) || nav_tri2(apex, right, l) < 0.0)
                {
                    left = l;
                    li = i;
                }
                else
                {
                    path.add(right);
                    apex = right;
                    left = apex;
                    li = ri;
                    i = ri + 1u;
                    continue;
                }
            }
            i += 1u;
        }
        if (path.full())
            return false;
        if (!(path.count() > 0u && all(path.last() == goal)))
            path.add(goal);
        return true;
    }
};

// ---- the navmesh build (kernel nav_build) -------------------------------------------------
public static const uint NAV_ERR_POLYS = 1u; // more than NAV_MAX_POLYS polygons
public static const uint NAV_ERR_GRID = 2u;  // the cost grid is not w * h

// The grid of a map: w x h cells of size `cell`, centered on the origin.
public struct NavGrid
{
    public uint w;
    public uint h;
    public float cell;
};
