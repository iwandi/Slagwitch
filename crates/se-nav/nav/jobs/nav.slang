// The nav module's jobs (spec 13 §4): every agent plans its own path.
//   nav_plan   A* over the navmesh polygons (crowd costs), the portal corridor shrunk by the
//              agent's radius, string pulling; the first NAV_PATH_MAX corners
//   nav_steer  desired velocity toward the next corner, arrival, stuck detection; the agent's
//              weight on its polygon (CrowdMark)
//   nav_crowd  each polygon's load: the weights recorded on it
// The algorithms are nav_lib.slang's, shared with the kernels (nav_kernels.slang: the navmesh
// build and host path queries, spec 15 C1).
import fabric;
import schema;
import nav_lib;

// NavPath.pts holds 16 floats, generated as a 4 x 4 matrix: float l is pts[l >> 2][l & 3]

// The mesh as the jobs see it: asset blobs, crowd loads through the polygons' crowd entities.
struct AssetCells : INavCells
{
    NavMesh m;
    Asset<NavCell> cells;
    uint cell(uint i) { return cells.get(m.cells, i).poly; }
};

struct AssetNav : INavSource
{
    NavMesh m;
    Asset<NavPoly> polys;
    Asset<NavLink> links;
    Asset<NavCell> cells;
    Lookup<NavCrowd> crowd;
    uint cell(uint i) { return cells.get(m.cells, i).poly; }
    NavPoly poly(uint i) { return polys.get(m.polys, i); }
    NavLink link(uint i) { return links.get(m.links, i); }
    float load(uint i, NavPoly p)
    {
        NavCrowd c;
        return crowd.get(p.crowd, c) ? c.mass : 0.0;
    }
};

// Corners into an agent's NavPath (at most NAV_PATH_MAX).
struct PathCorners : INavCorners
{
    NavPath p;
    uint count() { return p.n; }
    bool full() { return p.n >= NAV_PATH_MAX; }
    float2 last() { return float2(p.pts[(2u * p.n - 2u) >> 2][(2u * p.n - 2u) & 3u], p.pts[(2u * p.n - 1u) >> 2][(2u * p.n - 1u) & 3u]); }
    [mutating] void add(float2 q)
    {
        p.pts[(2u * p.n) >> 2][(2u * p.n) & 3u] = q.x;
        p.pts[(2u * p.n + 1u) >> 2][(2u * p.n + 1u) & 3u] = q.y;
        p.n += 1u;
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
    AssetNav src = { m, polys, links, cells, crowd };
    float2 start = pos.xz, goal = agent.goal.xz;
    uint s = nav_locate(m, src, start), g = nav_locate(m, src, goal);
    if (s == NAV_NONE)
    {
        start = nav_unstick(m, src, start, agent.radius);
        s = nav_locate(m, src, start);
    }
    NavSearch q;
    uint k = (s == NAV_NONE || g == NAV_NONE) ? NAV_NONE : q.astar(m, src, s, g, start, goal);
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
    PathCorners c = { path };
    c.p.n = 0u;
    bool complete = q.funnel(c, src, k, start, goal, agent.radius);
    path = c.p;
    path.complete = complete ? 1u : 0u;
    path.i = 0u;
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
    AssetCells ac = { m, cells };
    uint poly = nav_locate(m, ac, p);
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
