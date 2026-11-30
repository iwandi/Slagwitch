// P3b/P3d test: probes cast rays and shapes through both broadphase grids with the physics library.
import fabric;
import schema;
import physics_lib;

[Job("probe")]
[Phase("probe")]
void probe([Field("Transform.pos")] float3 pos, [Component("Probe")] inout Probe p, [InstanceId] uint id, Region_physics bodies,
           Region_static statics, Lookup<Hull> hull_refs, Asset<HullPoint> hull_points, Global<PhysicsWorld> world)
{
    float max_radius = world.value().max_radius;
    float max_static_radius = world.value().max_static_radius;
    Hulls hulls = Hulls(hull_refs, hull_points);
    float3 d = normalize(p.dir);
    float3 up = float3(0.0, p.half_height, 0.0);
    RayHit h = p.radius > 0.0
                   ? shape_cast(bodies, statics, hulls, pos - up, pos + up, p.radius, d, p.max_t, 0.001, max_radius, max_static_radius, id)
                   : raycast(bodies, statics, hulls, pos, d, p.max_t, max_radius, max_static_radius, id);
    p.hit_t = h.hit ? h.t : -1.0;
    p.hit_id = h.id;
    p.normal = h.normal;
}
