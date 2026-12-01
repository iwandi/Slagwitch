# 13 — Navigation: navmesh, A* per agent, crowds; a tower-defense stress test

Status: **N0–N4 implemented** (2026-11-30); §8 records what was built, where it differs and what is measured. A navigation mesh built from grid maps, A* and string pulling per agent in CPU jobs, a congestion cost per polygon, steering, and agent-agent collision. The consumer is a self-running tower defense meant as a **stress test**: every enemy plans its own path (no flow field shared by agents with one goal), replans on a timer, when its path runs out and when it is stuck; frozen enemies block lanes and make traffic. §6 lists the milestones (N0–N4), §7 the open questions.

## 1. Principles

- **Agents plan alone.** Each agent runs A* over the navmesh polygons from where it stands to its own goal, then string-pulls the corridor into waypoints. Nothing is shared between agents but the mesh and the crowd costs: the cost scales with agents and replans, which is the point.
- **Navigation is data and jobs.** The mesh lives in asset blobs; agents, paths and crowd loads are components; planning, steering and crowd counting are Slang jobs of the nav module. Games move agents with their own jobs from the desired velocity the nav module writes.
- **Congestion is a cost.** Agents record their weight on the polygon they stand in (keyed commands); A* multiplies a polygon's cost by its load per area. Jammed lanes get expensive and replanning agents take the open ground.

## 2. Maps (`maps/*.ron`)

```ron
Maps({
    "level": (cell: 1.0, rows: [
        "##########################",
        "#S....,,,,,,,,,,,,......E#",
        "##########################",
    ], legend: { "G": (tag: "gun"), "F": (tag: "freeze") }),
})
```

- `#` blocked, `.` walkable (cost 1), `,` walkable open ground (cost 2), `S` spawn and `E` exit (walkable, cost 1); the legend adds characters (`walk: cost` or blocked, a `tag` the game reads, e.g. tower sites). Cell (x, row) is centered at `origin + ((x + 0.5) cell, (row + 0.5) cell)` in the XZ plane, the map centered on the origin, rows running toward +Z.

## 3. The navmesh (`se-nav`)

- **Build** (the kernel `nav_build`, spec 15 C1; `NavMesh::build` calls it): walkable cells merged greedily into rectangles of one cost (convex polygons); polygons sharing an edge get a link each way with the shared segment as the portal; a cell table maps every cell to its polygon (point location in O(1)).
- **Assets** (nav module): `NavMesh` (blob ids, counts, grid size, cell size, origin), `NavPoly` (rect, cost, links, its crowd entity), `NavLink` (target polygon, portal), `NavCell` (polygon of a cell or none).
- **Crowd entities:** one `NavCrowd { load, area }` per polygon, spawned by `se_nav::install`.

## 4. Agents and jobs (nav module)

| Component | Fields |
|---|---|
| `NavAgent` | goal, speed, radius, weight (crowd load), replan interval and timer, stuck timer, last position, desired velocity (output), status (moving, no path, arrived), plans (count) |
| `NavPath` | waypoint count, index, complete flag, up to 8 waypoints (x, z) |
| `NavCrowd` | load, area |

| Job (phase) | Work |
|---|---|
| `nav_plan` (`nav_plan`) | Agents whose timer ran out, whose path is used up or who are stuck: A* over the polygons (binary heap, costs × crowd factor, Euclidean heuristic), the portal corridor shrunk by the agent's radius, string pulling (funnel); the first 8 corners; a new timer with jitter |
| `nav_steer` (`nav_steer`) | Desired velocity toward the next waypoint, waypoints advanced, arrival, stuck detection (little progress for a second forces a replan); records the agent's weight on its polygon |
| `nav_crowd` (`nav_crowd`) | Each polygon's load: the weights recorded on it this frame |

Projects list the three phases in that order before their movement phase.

## 5. The tower defense (`examples/towers`)

- A large map with lanes, open fields of rough ground and walls; spawns on one side, exits on the other; tower sites along the lanes.
- **Pure simulation:** endless waves of growing size; gun towers damage, freeze towers freeze (a frozen enemy stops, weighs much more and is pushed by nobody); enemies push each other out of overlap (mass-weighted, through the spatial domain) and out of walls; frozen enemies block lanes, the crowd cost sends later enemies around.
- Everything is drawn as procedural shapes (spec 12 §4); health bars over enemies (spec 12 §9.1); a HUD with wave, enemies, kills, leaks, plans per second and the planner's time.
- `--agents N` caps live enemies (stress level), `--interval S` sets the replan interval.

## 6. Milestones

| N | Deliverable | Exit test |
|---|---|---|
| **N0** | Maps (`maps/*.ron`), `se-nav` mesh build, assets, crowd entities, a Rust reference A* + funnel | Polygons cover exactly the walkable cells; links symmetric with correct portals; reference paths stay on walkable cells and are within 10 % of grid Dijkstra |
| **N1** | `nav_plan`, `nav_steer`, `nav_crowd` | 1 000 agents on a test map get the same path lengths as the reference (within 1 %); agents walk their paths to the goal |
| **N2** | Crowd cost | With a lane loaded, replanned paths take the other route |
| **N3** | Tower defense: map, towers, waves, freeze, collision, bars, HUD | Runs offscreen with jams forming behind frozen enemies and enemies rerouting; no overlaps beyond tolerance |
| **N4** | Stress numbers | Planner time per frame and plans per second at 1 000, 3 000 and 6 000 agents |

## 7. Open questions

| Id | Question | Assumption |
|---|---|---|
| NQ1 | Navmeshes from arbitrary geometry (Recast-style voxelization) | Later; grids cover the stress test |
| NQ2 | Polygons beyond 1 024 per mesh | The planner's arrays are fixed at 1 024 polygons |
| NQ3 | Local avoidance (RVO) instead of pushing | Pushing plus replanning first |
| NQ4 | Planning on the GPU | Later (spec 12); agents move on the CPU here |

## 8. Implemented (N0–N4)

| N | Result |
|---|---|
| N0 | `maps/*.ron` (se-schema `nav`: `MapCfg` with costs, tags, cell centers); `se-nav`: `NavMesh::build` (greedy rectangles of one cost, links with shared-edge portals, cell table), `install` (crowd entities, assets), the reference `find_path` (A*, then string pulling). |
| N1 | `nav/jobs/nav.slang`: `nav_plan` (A* with a binary heap, ties broken by polygon like the reference, every polygon entered where the line to the goal crosses its portal; funnel through portals shrunk by the agent's radius; the first 8 corners; a jittered timer; a start inside a wall steps to the nearest walkable cell), `nav_steer` (waypoints within 0.2, arrival, stuck after a second of little progress), `nav_crowd`. |
| N2 | Crowd cost: each polygon's cost × (1 + 2 × load / area); agents put their weight on their polygon each frame (keyed `CrowdMark` commands). |
| N3 | `examples/towers` (`towers.rs`): a 92 × 56 level with three lanes, rough fields, narrows and 24 tower sites; growing waves (or `--rate`), three enemy kinds, gun and freeze towers; frozen enemies weigh 1 000 (pushing) and 8 (crowd load); mass-weighted pushing through the spatial domain and out of walls; procedural shapes for everything; health bars; a HUD. `--map maze` adds 900 pillars (547 polygons, 2 102 links). |
| N4 | Measured below. |

(Spec 15 C1, 2026-12-01: the build is the Slang kernel `nav_build`; the Rust reference A* is gone, host queries run the jobs' own A* and funnel through the kernel `nav_find_path`, and the tests below run against the kernels.)

**Tests**: `se-nav` unit tests (polygons cover exactly the walkable cells, symmetric links, a corner path stays on the mesh, 60 random paths on a maze between the straight line and 1.1 × the 8-connected grid optimum), `se-nav/tests/plan.rs` (1 000 agents: the jobs' paths match the reference corner for corner for at least 95 %, the rest within 1 % in length; 300 agents walk to the goal and stay on the mesh; a loaded lane sends the replan through the other route).

**Measured** (RTX 4070 Ti host, 16 workers; `towers --map maze --rate 200 --interval 0.5 --nobars`, averages over the last 5 s of 50 s): every agent replans every 0.5 s (with jitter) plus when stuck or its 8 corners run out.

| Agents | Plans per second | `nav_plan` | `nav_steer` | `enemy_push` | Simulation per step |
|---|---|---|---|---|---|
| 1 000 | 2 030 | 0.77 ms | 0.10 ms | 0.37 ms | 1.6 ms |
| 3 000 | 6 070 | 1.15 ms | 0.18 ms | 0.60 ms | 2.4 ms |
| 6 000 | 12 100 | 1.42 ms | 0.34 ms | 0.75 ms | 2.95 ms |

About 200 A* searches over 547 polygons and the funnel per frame fit in 1.4 ms across the workers. On the normal level (155 polygons) 1 100 agents with bars plan in 0.1 ms per step. Lanes jam at the narrows and behind frozen enemies; replanning agents spread into the open fields and side corridors (crowd cost, stuck detection).

| Deviation | Why |
|---|---|
| `NavCrowd.mass` instead of `load` | A field named `load` collides with the generated `load()` loader |
| `NavPath.pts` is `Array(F32, 16)`, a 4 × 4 matrix in Slang (`pts[l >> 2][l & 3]`) | Sixteen F32 lanes are spelled as `matrix<float,4,4>` by the schema generator |
| A* enters a polygon where the straight line to the goal crosses the portal (else the better endpoint), not at the portal's middle | Midpoints of long portals made paths up to 50 % longer than the grid optimum |
| The tower defense's hit and status jobs are separate | A job with `Commands<E>` runs only over the instances that received some: counting plans and leaks needs a job over every enemy |

| Open | |
|---|---|
| NQ1–NQ4 | As in §7 |
| NQ5 | A* scratch is a 70 KB struct on the worker's stack; a per-worker arena would avoid it |
| NQ6 | Maps beyond 1 024 polygons (the fixed arrays), hierarchical planning for larger maps |
