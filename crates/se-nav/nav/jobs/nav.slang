// The nav module's jobs (spec 13 §4): every agent plans its own path.
//   nav_plan   A* over the navmesh polygons (crowd costs), the portal corridor shrunk by the
//              agent's radius, string pulling; the first NAV_PATH_MAX corners
//   nav_steer  desired velocity toward the next corner, arrival, stuck detection; the agent's
//              weight on its polygon (CrowdMark)
//   nav_crowd  each polygon's load: the weights recorded on it
// The same algorithm as se_nav::NavMesh::find_path (the tests compare them).
import fabric;
import schema;

static const uint NAV_MAX_POLYS = 1024u;
static const uint NAV_HEAP = 4096u;
static const uint NAV_NONE = 0xFFFFFFFFu;
static const float NAV_CROWD_K = 2.0;
static const uint NAV_PATH_MAX = 8u;
// NavPath.pts holds 16 floats, generated as a 4 x 4 matrix: float l is pts[l >> 2][l & 3]

static const uint NAV_MOVING = 0u;
static const uint NAV_NO_PATH = 1u;
static const uint NAV_ARRIVED = 2u;

float nav_tri2(float2 a, float2 b, float2 c) { return (c.x - a.x) * (b.y - a.y) - (b.x - a.x) * (c.y - a.y); }

// Where to cross portal a-b coming from `from` toward `goal`: where the straight line crosses
// it, else the endpoint with the shorter detour.
float2 nav_cross(float2 a, float2 b, float2 from, float2 goal)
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

uint nav_locate(NavMesh m, Asset<NavCell> cells, float2 p)
{
    float fx = floor((p.x - m.origin.x) / m.cell);
    float fr = floor((p.y - m.origin.y) / m.cell);
    if (fx < 0.0 || fr < 0.0 || fx >= float(m.w) || fr >= float(m.h))
        return NAV_NONE;
    return cells.get(m.cells, uint(fr) * m.w + uint(fx)).poly;
}

// (k, p) before (k2, p2): lower cost first, then the lower polygon (as the Rust reference).
bool nav_before(float k, uint p, float k2, uint p2) { return k < k2 || (k == k2 && p < p2); }

// An agent pushed into a blocked cell starts from the nearest point of a walkable neighbor cell.
float2 nav_unstick(NavMesh m, Asset<NavCell> cells, float2 p, float radius)
{
    float best = 1e30;
    float2 out = p;
    int cx = int(floor((p.x - m.origin.x) / m.cell)), cr = int(floor((p.y - m.origin.y) / m.cell));
    for (int dr = -1; dr <= 1; ++dr)
    {
        for (int dx = -1; dx <= 1; ++dx)
        {
            int x = cx + dx, r = cr + dr;
            if (x < 0 || r < 0 || x >= int(m.w) || r >= int(m.h) || cells.get(m.cells, uint(r) * m.w + uint(x)).poly == NAV_NONE)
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
struct NavHeap
{
    uint node[NAV_HEAP];
    float key[NAV_HEAP];
    uint n;

    [mutating] void push(float k, uint p)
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

    [mutating] uint pop()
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
struct NavSearch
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
    [mutating] uint astar(NavMesh m, Asset<NavPoly> polys, Asset<NavLink> links, Lookup<NavCrowd> crowd, uint s, uint g, float2 start, float2 goal)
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
            NavPoly pp = polys.get(m.polys, p);
            for (uint li = pp.first; li < pp.first + pp.count; ++li)
            {
                NavLink l = links.get(m.links, li);
                uint t = l.to;
                if (t >= n || closed[t] != 0u)
                    continue;
                float2 x = nav_cross(l.a, l.b, entry[p], goal);
                NavPoly tp = polys.get(m.polys, t);
                float area = max((tp.rect.z - tp.rect.x) * (tp.rect.w - tp.rect.y), 1e-6);
                NavCrowd c;
                float load = crowd.get(tp.crowd, c) ? c.mass : 0.0;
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

    // String pulling through the corridor's portals (simple stupid funnel); writes up to
    // NAV_PATH_MAX corners into `path`.
    [mutating] void funnel(inout NavPath path, NavMesh m, Asset<NavLink> links, uint k, float2 start, float2 goal, float radius)
    {
        pl[0] = start;
        pr[0] = start;
        float2 from = start;
        for (uint i = 0u; i < k; ++i)
        {
            NavLink l = links.get(m.links, chain[i]);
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
        uint out = 0u;
        path.complete = 0u;
        uint i = 1u;
        while (i < total && out < NAV_PATH_MAX)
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
                    path.pts[(2u * out) >> 2][(2u * out) & 3u] = left.x;
                    path.pts[(2u * out + 1u) >> 2][(2u * out + 1u) & 3u] = left.y;
                    out += 1u;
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
                    path.pts[(2u * out) >> 2][(2u * out) & 3u] = right.x;
                    path.pts[(2u * out + 1u) >> 2][(2u * out + 1u) & 3u] = right.y;
                    out += 1u;
                    apex = right;
                    left = apex;
                    li = ri;
                    i = ri + 1u;
                    continue;
                }
            }
            i += 1u;
        }
        if (out < NAV_PATH_MAX)
        {
            bool at_goal = out > 0u && path.pts[(2u * out - 2u) >> 2][(2u * out - 2u) & 3u] == goal.x && path.pts[(2u * out - 1u) >> 2][(2u * out - 1u) & 3u] == goal.y;
            if (!at_goal)
            {
                path.pts[(2u * out) >> 2][(2u * out) & 3u] = goal.x;
                path.pts[(2u * out + 1u) >> 2][(2u * out + 1u) & 3u] = goal.y;
                out += 1u;
            }
            path.complete = 1u;
        }
        path.n = out;
        path.i = 0u;
    }
};

[Job("nav_plan")]
[Phase("nav_plan")]
void nav_plan([Component("NavAgent")] inout NavAgent agent, [Component("NavPath")] inout NavPath path, [Field("Transform.pos")] float3 pos,
              [InstanceId] uint id, Asset<NavMesh> meshes, Asset<NavPoly> polys, Asset<NavLink> links, Asset<NavCell> cells,
              Lookup<NavCrowd> crowd, Frame frame)
{
    agent.replan -= frame.dt;
    bool used_up = path.i >= path.n && path.complete == 0u;
    if (agent.status == NAV_ARRIVED || (agent.replan > 0.0 && !used_up))
        return;
    // a new timer, spread by id so replans do not bunch up
    agent.replan = agent.interval * (0.75 + 0.5 * float((id * 2654435761u) >> 24) / 255.0);
    agent.plans += 1u;
    NavMesh m = meshes.get(agent.mesh, 0u);
    float2 start = pos.xz, goal = agent.goal.xz;
    uint s = nav_locate(m, cells, start), g = nav_locate(m, cells, goal);
    if (s == NAV_NONE)
    {
        start = nav_unstick(m, cells, start, agent.radius);
        s = nav_locate(m, cells, start);
    }
    NavSearch q;
    uint k = (s == NAV_NONE || g == NAV_NONE) ? NAV_NONE : q.astar(m, polys, links, crowd, s, g, start, goal);
    if (k == NAV_NONE)
    {
        agent.status = NAV_NO_PATH;
        path.n = 0u;
        path.i = 0u;
        path.complete = 0u;
        agent.replan = 0.5;
        return;
    }
    agent.status = NAV_MOVING;
    q.funnel(path, m, links, k, start, goal, agent.radius);
}

[Job("nav_steer")]
[Phase("nav_steer")]
void nav_steer([Component("NavAgent")] inout NavAgent agent, [Component("NavPath")] inout NavPath path, [Field("Transform.pos")] float3 pos,
               Asset<NavMesh> meshes, Asset<NavPoly> polys, Asset<NavCell> cells, [PerSlot(1)] CommandBuffer<CrowdMark> marks, Frame frame)
{
    float2 p = pos.xz;
    // little progress for a second while it should move: plan again (around what blocks it)
    float moved = distance(p, agent.last.xz);
    agent.last = pos;
    bool moving = agent.status == NAV_MOVING && path.i < path.n;
    if (moving && moved < 0.25 * agent.speed * frame.dt)
        agent.stuck += frame.dt;
    else
        agent.stuck = 0.0;
    if (agent.stuck > 1.0)
    {
        agent.replan = 0.0;
        agent.stuck = 0.0;
    }
    float reach = 0.2;
    while (path.i < path.n && distance(p, float2(path.pts[(2u * path.i) >> 2][(2u * path.i) & 3u], path.pts[(2u * path.i + 1u) >> 2][(2u * path.i + 1u) & 3u])) < reach)
        path.i += 1u;
    if (path.i >= path.n)
    {
        if (path.complete != 0u && path.n > 0u)
            agent.status = NAV_ARRIVED;
        agent.desired = float3(0.0);
    }
    else
    {
        float2 d = float2(path.pts[(2u * path.i) >> 2][(2u * path.i) & 3u], path.pts[(2u * path.i + 1u) >> 2][(2u * path.i + 1u) & 3u]) - p;
        float l = length(d);
        float2 v = l > 1e-5 ? d / l * agent.speed : float2(0.0);
        agent.desired = float3(v.x, 0.0, v.y);
    }
    NavMesh m = meshes.get(agent.mesh, 0u);
    uint poly = nav_locate(m, cells, p);
    if (poly != NAV_NONE)
    {
        CrowdMark c;
        c.cell = polys.get(m.polys, poly).crowd;
        c.weight = agent.weight;
        marks.record(c);
    }
}

[Job("nav_crowd")]
[Phase("nav_crowd")]
[With("NavCrowd")]
void nav_crowd([Field("NavCrowd.mass")] out float mass, Commands<CrowdMark> q)
{
    float s = 0.0;
    for (uint k = 0u; k < q.count(); ++k)
        s += q.get(k).weight;
    mass = s;
}
