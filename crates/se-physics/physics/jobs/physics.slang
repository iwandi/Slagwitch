// Slang-Eng physics (spec 08, P1): rigid bodies as Slang jobs on the fabric.
//
// The solver is a port of box3d's Soft Step solver (Erin Catto, MIT license, see
// https://github.com/erincatto/box3d): soft contact constraints, substepping with a biased solve
// and an unbiased relax iteration, friction and twist friction at the manifold's friction center,
// warm starting, graph coloring. Collision (sphere, box) is our own: SAT + face clipping.
//
//   broad    find_pairs        Region query; the larger body of a pair (then the lower id) emits
//                              Pair to the smaller one (its owner)
//   pairs    new_contacts      owners spawn contacts for new pairs, prune dead ones from their list
//   narrow   narrow            manifold, warm-start matching, constraint preparation; contacts whose
//                              bodies moved apart despawn
//   substep  integrate_velocities -> warm_start -> solve -> integrate_positions -> relax  (x steps)
//   finish   restitution -> finalize -> rest_timers   bounce, transforms from dp / dq, sleep timers
//   islands  propagate (x8)    island minimum of the sleep timers over touching contacts and joints
//
// Joints (P3a, box3d revolute / spherical / weld / distance joints; P3c prismatic and wheel joints): joint_prepare (narrow), then
// joint_warm_start / joint_solve / joint_relax colored in each substep, before the contact stages.
//   sleep    fall_asleep       islands at rest for SLEEP_TIME sleep (tag Sleeping)
import fabric;
import schema;
import physics_lib;

static const float CONTACT_HERTZ = 30.0;
static const float CONTACT_ZETA = 10.0;
static const float CONTACT_SPEED = 3.0;             // max push-out speed (m/s)
static const float MAX_LINEAR_SPEED = 400.0;
static const float MAX_ROTATION = 0.25 * 3.14159265;  // per substep
static const float MATCH_DISTANCE = 0.05;           // warm start: same point if its anchor moved less
static const float MIN_FRICTION_WEIGHT = 0.01;
static const float RESTITUTION_THRESHOLD = 1.0;   // m/s: slower impacts do not bounce
static const float SLEEP_SPEED = 0.05;             // m/s at the body's bounding radius
static const float SLEEP_TIME = 0.5;               // s at rest before an island sleeps
static const float WAKE_TIME = 0.1;                // a body that moved this recently wakes what it touches

// ---- soft constraints (box3d b3MakeSoft) -------------------------------------------------------
struct Soft
{
    float bias_rate;
    float mass_scale;
    float impulse_scale;
};

Soft make_soft(float hertz, float zeta, float h)
{
    Soft s;
    if (hertz == 0.0)
    {
        s.bias_rate = 0.0;
        s.mass_scale = 0.0;
        s.impulse_scale = 0.0;
        return s;
    }
    float omega = 2.0 * 3.14159265 * hertz;
    float a1 = 2.0 * zeta + h * omega;
    float a2 = h * omega * a1;
    float a3 = 1.0 / (1.0 + a2);
    s.bias_rate = omega / a1;
    s.mass_scale = a2 * a3;
    s.impulse_scale = a3;
    return s;
}

float substep(Frame frame) { return frame.dt / float(max(frame.steps, 1u)); }

// box3d: contact stiffness at most 1/8 of the substep rate; static contacts twice as stiff
Soft contact_soft(Frame frame, bool is_static)
{
    float h = substep(frame);
    float hertz = min(CONTACT_HERTZ, 0.125 / h);
    return is_static ? make_soft(2.0 * hertz, 0.5 * CONTACT_ZETA, h) : make_soft(hertz, CONTACT_ZETA, h);
}

// ---- broadphase --------------------------------------------------------------------------------
// `max_radius`: the largest bounding radius of a dynamic body. Awake bodies and statics query;
// of two querying bodies the larger (then the lower id) emits the pair, a sleeping body's pairs
// come from whoever queries it (spec 08 §7 PQ3)
[Job("find_pairs")]
[Phase("broad")]
[Without("Sleeping")]
[BatchBytes(8192)] // queries are long: small batches spread them over the workers
void find_pairs([Field("Transform.pos")] float3 pos, [Field("Transform.rot")] float4 rot, [Field("Collider.shape")] uint shape,
                [Field("Collider.extent")] float3 extent, [Field("Collider.radius")] float r, [Field("Collider.group")] uint group,
                [InstanceId] uint id, [Handle] uint64_t me,
                Region_physics near, Lookup<Body> bodies, Lookup<Rest> rest, Lookup<Mass> masses, [PerSlot(64)] CommandBuffer<Pair> pairs,
                Global<PhysicsWorld> world)
{
    float max_radius = world.value().max_radius;
    bool dynamic = bodies.has(me);
    // a pair needs a body that responds: statics and kinematic bodies never touch each other
    Mass mm;
    bool responds = masses.get(me, mm) && mm.inv_mass > 0.0;
    float3 ha = aabb_half(shape, extent, rot);
    // dynamic bodies are at most max_radius large
    float3 e = ha + float3(max_radius + AABB_MARGIN);
    Query_physics q = near.box(pos - e, pos + e);
    uint k;
    while (q.next(k))
    {
        uint other = near.id(k);
        if (other == id)
            continue;
        if (group != 0u && near.Collider_group(k) == group)
            continue; // same collision group (e.g. the parts of a ragdoll)
        float rb = near.Collider_radius(k);
        uint64_t hb_ = bodies.handle_of(other);
        bool other_static = !bodies.has(hb_);
        if (other_static)
            continue; // statics emit their pairs (and two statics never touch)
        Mass mo;
        if (!responds && !(masses.get(hb_, mo) && mo.inv_mass > 0.0))
            continue;
        if (dynamic)
        {
            // of two dynamic bodies the larger (then the lower id) emits; sleeping bodies do not query
            Rest ro;
            bool other_sleeps = rest.get(hb_, ro) && ro.asleep != 0u;
            if (!other_sleeps && (rb > r || (rb == r && other < id)))
                continue;
        }
        float3 hb = aabb_half(near.Collider_shape(k), near.Collider_extent(k), near.Transform_rot(k));
        if (!aabbs_touch(pos, ha, near.Transform_pos(k), hb))
            continue;
        Pair p;
        p.owner = hb_;
        p.other = me;
        pairs.record(p);
    }
}

// ---- contact creation --------------------------------------------------------------------------
[Job("new_contacts")]
[Phase("pairs")]
[BatchBytes(4096)]
void new_contacts([Span("Contacts.other")] Span<uint64_t> others, [Span("Contacts.contact")] Span<uint64_t> owned,
                  [Span("JointEdges.other")] Span<uint64_t> joined, [Handle] uint64_t me,
                  Commands<Pair> found, Lookup<ContactPair> contacts, [PerSlot(64)] [RecordWords(5)] WorldCommands world)
{
    // drop list entries of despawned contacts (back to front: indices stay valid)
    for (int k = int(owned.count()) - 1; k >= 0; --k)
    {
        if (!contacts.has(owned.get(uint(k))))
            world.remove_at(me, COMP_Contacts, uint(k));
    }
    for (uint j = 0u; j < found.count(); ++j)
    {
        Pair p = found.get(j);
        bool exists = false;
        for (uint k = 0u; k < joined.count(); ++k)
            exists = exists || joined.get(k) == p.other; // joined bodies do not collide
        for (uint k = 0u; k < others.count(); ++k)
        {
            if (others.get(k) == p.other && contacts.has(owned.get(k)))
            {
                exists = true;
                break;
            }
        }
        if (exists)
            continue;
        uint64_t c = world.spawn(PATTERN_contact);
        ContactPair cp;
        cp.a = me;
        cp.b = p.other;
        cp.fresh = 1u;
        world.add_value(c, cp);
    }
}

// ---- packed constraint (Manifold k0..k4 + state, layout in physics.ron, spec 08 PQ6) -----------
struct Con
{
    uint points;
    float3 normal;
    float3 tangent1;
    float3 center_a;
    float3 center_b;
    float3 tangent_mass; // inverse 2x2: 11, 22, 12
    float friction;
    float twist_mass;
    float m_a;
    float m_b;
    float3x3 i_a;
    float3x3 i_b;
    uint3 ref_a;
    uint3 ref_b;
    float4 base_sep;
    float4 normal_mass;
    float4 lever;
    float4 rel_vel; // normal velocity at the start of the step (restitution)
    bool inactive;  // no awake body: kept for warm starting, not solved
    float3 ra[4];
    float3 rb[4];
};

float3x3 sym(float xx, float yy, float zz, float xy, float xz, float yz)
{
    return float3x3(float3(xx, xy, xz), float3(xy, yy, yz), float3(xz, yz, zz));
}

Con unpack(float4x4 k0, float4x4 k1, float4x4 k2, float4x4 k3, float4x4 k4)
{
    Con c;
    c.normal = k0[0].xyz;
    c.points = asuint(k0[0].w);
    c.tangent1 = k0[1].xyz;
    c.friction = k0[1].w;
    c.center_a = k0[2].xyz;
    c.twist_mass = k0[2].w;
    c.center_b = k0[3].xyz;
    c.m_a = k0[3].w;
    c.m_b = k1[0].x;
    c.i_a = sym(k1[0].y, k1[0].z, k1[0].w, k1[1].x, k1[1].y, k1[1].z);
    c.i_b = sym(k1[1].w, k1[2].x, k1[2].y, k1[2].z, k1[2].w, k1[3].x);
    c.tangent_mass = k1[3].yzw;
    c.ref_a = asuint(k2[0].xyz);
    c.ref_b = uint3(asuint(k2[0].w), asuint(k2[1].x), asuint(k2[1].y));
    c.inactive = asuint(k2[1].z) != 0u;
    c.base_sep = k2[2];
    c.normal_mass = k2[3];
    for (uint i = 0u; i < 4u; ++i)
    {
        c.ra[i] = k3[i].xyz;
        c.lever[i] = k3[i].w;
        c.rb[i] = k4[i].xyz;
        c.rel_vel[i] = k4[i].w;
    }
    return c;
}

void pack(Con c, out float4x4 k0, out float4x4 k1, out float4x4 k2, out float4x4 k3, out float4x4 k4)
{
    k0[0] = float4(c.normal, asfloat(c.points));
    k0[1] = float4(c.tangent1, c.friction);
    k0[2] = float4(c.center_a, c.twist_mass);
    k0[3] = float4(c.center_b, c.m_a);
    float3x3 a = c.i_a;
    float3x3 b = c.i_b;
    k1[0] = float4(c.m_b, a[0][0], a[1][1], a[2][2]);
    k1[1] = float4(a[0][1], a[0][2], a[1][2], b[0][0]);
    k1[2] = float4(b[1][1], b[2][2], b[0][1], b[0][2]);
    k1[3] = float4(b[1][2], c.tangent_mass);
    k2[0] = float4(asfloat(c.ref_a), asfloat(c.ref_b.x));
    k2[1] = float4(asfloat(c.ref_b.y), asfloat(c.ref_b.z), asfloat(c.inactive ? 1u : 0u), 0.0);
    k2[2] = c.base_sep;
    k2[3] = c.normal_mass;
    for (uint i = 0u; i < 4u; ++i)
    {
        k3[i] = float4(c.ra[i], c.lever[i]);
        k4[i] = float4(c.rb[i], c.rel_vel[i]);
    }
}

// ---- narrowphase + constraint preparation (box3d b3PrepareContacts) ----------------------------
[Job("narrow")]
[Phase("narrow")]
void narrow([Field("ContactPair.a")] uint64_t a, [Field("ContactPair.b")] uint64_t b, [Field("ContactPair.fresh")] inout uint fresh,
            [Field("Manifold.k0")] inout float4x4 k0, [Field("Manifold.k1")] inout float4x4 k1, [Field("Manifold.k2")] inout float4x4 k2,
            [Field("Manifold.k3")] inout float4x4 k3, [Field("Manifold.k4")] inout float4x4 k4, [Field("Manifold.state")] inout float4x4 state,
            [Field("Manifold.local_a")] inout float local_a[12], [Field("Manifold.restitution")] out float restitution,
            [Handle] uint64_t me, Lookup<Transform> xf, Lookup<Collider> col, Lookup<Mass> mass, Lookup<Body> body, Lookup<Rest> rest,
            Lookup<Hull> hull_refs, Asset<HullPoint> hull_points, [PerSlot(6)] [RecordWords(4)] WorldCommands world)
{
    Hulls hulls = Hulls(hull_refs, hull_points);
    // previous step: points, normal, tangent, impulses (warm starting)
    uint old_n = asuint(k0[0].w);
    float3 old_n_dir = k0[0].xyz;
    float3 old_t1 = k0[1].xyz;
    float4 old_impulse = state[0];
    float3 old_friction = state[1].x * old_t1 + state[1].y * cross(old_t1, old_n_dir);
    float old_twist = state[1].z;
    float old_local[12] = local_a;

    bool was_dormant = asuint(k2[1].z) != 0u;
    Con c = unpack(k0, float4x4(0.0), float4x4(0.0), float4x4(0.0), float4x4(0.0));
    c.points = 0u;
    c.inactive = false;
    restitution = 0.0;
    Transform ta, tb;
    Collider ca, cb;
    if (!xf.get(a, ta) || !xf.get(b, tb) || !col.get(a, ca) || !col.get(b, cb))
    {
        world.despawn(me); // a body is gone
        k0[0].w = asfloat(0u);
        return;
    }
    if (fresh != 0u)
    {
        Contacts e;
        e.other = b;
        e.contact = me;
        world.push_value(a, e); // the owner's list finds this pair from now on
        fresh = 0u;
    }
    if (!aabbs_touch(ta.pos, aabb_half(ca.shape, ca.extent, ta.rot), tb.pos, aabb_half(cb.shape, cb.extent, tb.rot)))
    {
        world.despawn(me); // moved apart
        k0[0].w = asfloat(0u);
        return;
    }
    // sleep: a sleeping body is static for this contact; a body that moved recently wakes a
    // sleeping one it touches; with no awake body the manifold is kept as it is, unsolved
    Rest ra_, rb_;
    bool has_ra = rest.get(a, ra_);
    bool has_rb = rest.get(b, rb_);
    bool sleep_a = has_ra && ra_.asleep != 0u;
    bool sleep_b = has_rb && rb_.asleep != 0u;
    bool awake_a = has_ra && !sleep_a;
    bool awake_b = has_rb && !sleep_b;
    Rest woken;
    woken.timer = 0.0;
    woken.island = 0.0;
    woken.asleep = 0u;
    if (sleep_a && awake_b && rb_.timer < WAKE_TIME)
    {
        world.remove(a, COMP_Sleeping);
        world.add_value(a, woken);
    }
    if (sleep_b && awake_a && ra_.timer < WAKE_TIME)
    {
        world.remove(b, COMP_Sleeping);
        world.add_value(b, woken);
    }
    if (!awake_a && !awake_b)
    {
        k2[1].z = asfloat(1u);
        if (!was_dormant)
            world.add(me, COMP_Dormant); // out of the solver until a body wakes
        return;
    }
    if (was_dormant)
        world.remove(me, COMP_Dormant);
    k1 = float4x4(0.0);
    k2 = float4x4(0.0);
    k3 = float4x4(0.0);
    k4 = float4x4(0.0);
    HullShape ha, hb;
    ha.count = 0u;
    hb.count = 0u;
    if (ca.shape == SHAPE_HULL)
        hulls.get(a, ha);
    if (cb.shape == SHAPE_HULL)
        hulls.get(b, hb);
    Points pts = collide(ta, ca, ha, tb, cb, hb);
    float3 n = pts.normal;
    float3 t1 = perp(n);
    float3 t2 = cross(t1, n);

    // dynamic bodies respond; kinematic ones (zero inverse mass) move with their velocity and push
    // (the solver reads their state but never changes it); statics have neither
    Mass ma, mb;
    bool ma_ = awake_a && mass.get(a, ma);
    bool mb_ = awake_b && mass.get(b, mb);
    bool da = ma_ && ma.inv_mass > 0.0;
    bool db = mb_ && mb.inv_mass > 0.0;
    bool sa_ = ma_ && body.has(a); // has a state the solver reads
    bool sb_ = mb_ && body.has(b);
    Body ba, bb;
    float3 va = float3(0.0), wa = float3(0.0), vb = float3(0.0), wb = float3(0.0);
    if (sa_ && body.get(a, ba))
    {
        va = ba.state[0].xyz;
        wa = ba.state[1].xyz;
    }
    if (sb_ && body.get(b, bb))
    {
        vb = bb.state[0].xyz;
        wb = bb.state[1].xyz;
    }
    c.m_a = da ? ma.inv_mass : 0.0;
    c.m_b = db ? mb.inv_mass : 0.0;
    c.i_a = da ? ma.inv_inertia_world : zero3();
    c.i_b = db ? mb.inv_inertia_world : zero3();
    c.points = pts.n;
    c.normal = n;
    c.tangent1 = t1;
    c.friction = sqrt(ca.friction * cb.friction);
    restitution = max(ca.restitution, cb.restitution);
    c.ref_a = sa_ ? body.resolve(a) : uint3(FAB_NO_REF, 0u, 0u);
    c.ref_b = sb_ ? body.resolve(b) : uint3(FAB_NO_REF, 0u, 0u);
    float4 impulses = float4(0.0);
    float3 center_a = float3(0.0);
    float3 center_b = float3(0.0);
    float weights = 0.0;
    for (uint i = 0u; i < 4u; ++i)
    {
        c.ra[i] = float3(0.0);
        c.rb[i] = float3(0.0);
        c.base_sep[i] = 0.0;
        c.normal_mass[i] = 0.0;
        c.lever[i] = 0.0;
        c.rel_vel[i] = 0.0;
        if (i >= pts.n)
            continue;
        float3 ra = pts.p[i] - ta.pos;
        float3 rb = pts.p[i] - tb.pos;
        c.ra[i] = ra;
        c.rb[i] = rb;
        float3 la = qinvrot(ta.rot, ra);
        set3(local_a, i, la);
        float s = pts.s[i];
        c.base_sep[i] = s - dot(rb - ra, n);
        for (uint j = 0u; j < old_n; ++j)
        {
            float3 dl = la - get3(old_local, j);
            if (dot(dl, dl) < MATCH_DISTANCE * MATCH_DISTANCE)
                impulses[i] = old_impulse[j];
        }
        c.rel_vel[i] = dot(n, (vb + cross(wb, rb)) - (va + cross(wa, ra)));
        float3 rna = cross(ra, n);
        float3 rnb = cross(rb, n);
        float k = c.m_a + c.m_b + dot(rna, mul(c.i_a, rna)) + dot(rnb, mul(c.i_b, rnb));
        c.normal_mass[i] = k > 0.0 ? 1.0 / k : 0.0;
        float w = clamp(2.0 - s / SPECULATIVE, MIN_FRICTION_WEIGHT, 1.0);
        center_a += w * ra;
        center_b += w * rb;
        weights += w;
    }
    float2 friction_impulse = float2(0.0);
    float twist_impulse = 0.0;
    if (pts.n > 0u)
    {
        center_a /= weights;
        center_b /= weights;
        for (uint i = 0u; i < pts.n; ++i)
            c.lever[i] = length(c.ra[i] - center_a);
        float3 rta1 = cross(center_a, t1);
        float3 rta2 = cross(center_a, t2);
        float3 rtb1 = cross(center_b, t1);
        float3 rtb2 = cross(center_b, t2);
        float k11 = c.m_a + c.m_b + dot(rta1, mul(c.i_a, rta1)) + dot(rtb1, mul(c.i_b, rtb1));
        float k22 = c.m_a + c.m_b + dot(rta2, mul(c.i_a, rta2)) + dot(rtb2, mul(c.i_b, rtb2));
        float k12 = dot(rta1, mul(c.i_a, rta2)) + dot(rtb1, mul(c.i_b, rtb2));
        float det = k11 * k22 - k12 * k12;
        float inv = det != 0.0 ? 1.0 / det : 0.0;
        c.tangent_mass = float3(k22 * inv, k11 * inv, -k12 * inv);
        float kt = dot(n, mul(c.i_a + c.i_b, n));
        c.twist_mass = kt > 0.0 ? 1.0 / kt : 0.0;
        if (old_n > 0u)
        {
            friction_impulse = float2(dot(old_friction, t1), dot(old_friction, t2));
            twist_impulse = old_twist;
        }
    }
    c.center_a = center_a;
    c.center_b = center_b;
    pack(c, k0, k1, k2, k3, k4);
    state = float4x4(0.0);
    state[0] = impulses;
    state[1] = float4(friction_impulse, twist_impulse, 0.0);
}

// ---- substeps ----------------------------------------------------------------------------------
[Job("integrate_velocities")]
[Phase("substep")]
[Without("Sleeping")]
void integrate_velocities([Field("Body.state")] inout float4x4 b, [Component("Mass")] Mass ms, Frame frame, Global<PhysicsWorld> world)
{
    float3 gravity = world.value().gravity;
    if (ms.inv_mass == 0.0)
        return;
    float h = substep(frame);
    float lin = 1.0 / (1.0 + h * ms.damping.x);
    float ang = 1.0 / (1.0 + h * ms.damping.y);
    b[0].xyz = h * ms.gravity_scale * gravity + lin * b[0].xyz;
    b[1].xyz = ang * b[1].xyz;
}

// The state of a body for a constraint: a static body has none (zero velocity, no motion).
struct State
{
    float3 v;
    float3 w;
    float3 dp;
    float4 dq;
};

State load_state(RWLookup<Body> bodies, uint3 r, out bool dynamic)
{
    Body x;
    dynamic = bodies.get_at(r, x);
    State s;
    s.v = dynamic ? x.state[0].xyz : float3(0.0);
    s.w = dynamic ? x.state[1].xyz : float3(0.0);
    s.dp = dynamic ? x.state[2].xyz : float3(0.0);
    s.dq = dynamic ? x.state[3] : float4(0.0, 0.0, 0.0, 1.0);
    return s;
}

void store_state(RWLookup<Body> bodies, uint3 r, State s)
{
    Body x;
    x.state[0] = float4(s.v, 0.0);
    x.state[1] = float4(s.w, 0.0);
    x.state[2] = float4(s.dp, 0.0);
    x.state[3] = s.dq;
    bodies.set_at(r, x);
}

[Job("warm_start")]
[Phase("substep")]
[Without("Dormant")]
[Colored("ContactPair.a,ContactPair.b")]
[After("joint_warm_start")]
void warm_start([Field("ContactPair.a")] uint64_t a, [Field("Manifold.k0")] float4x4 k0, [Field("Manifold.k1")] float4x4 k1,
                [Field("Manifold.k2")] float4x4 k2, [Field("Manifold.k3")] float4x4 k3, [Field("Manifold.k4")] float4x4 k4,
                [Field("Manifold.state")] float4x4 state, RWLookup<Body> bodies)
{
    Con c = unpack(k0, k1, k2, k3, k4);
    if (c.points == 0u || c.inactive)
        return;
    bool da, db;
    State sa = load_state(bodies, c.ref_a, da);
    State sb = load_state(bodies, c.ref_b, db);
    float3 n = c.normal;
    float3 t2 = cross(c.tangent1, n);
    float total = 0.0;
    float3 moment_a = float3(0.0);
    float3 moment_b = float3(0.0);
    for (uint i = 0u; i < c.points; ++i)
    {
        total += state[0][i];
        moment_a += state[0][i] * c.ra[i];
        moment_b += state[0][i] * c.rb[i];
    }
    float3 friction = state[1].x * c.tangent1 + state[1].y * t2;
    float3 linear = friction + total * n;
    float3 twist = state[1].z * n;
    float3 ang_a = cross(moment_a, n) + cross(c.center_a, friction) + twist;
    float3 ang_b = cross(moment_b, n) + cross(c.center_b, friction) + twist;
    if (da)
    {
        sa.v -= c.m_a * linear;
        sa.w -= mul(c.i_a, ang_a);
        store_state(bodies, c.ref_a, sa);
    }
    if (db)
    {
        sb.v += c.m_b * linear;
        sb.w += mul(c.i_b, ang_b);
        store_state(bodies, c.ref_b, sb);
    }
}

// current separation of point i from the step's body motion (box3d: fixed anchors)
float separation(Con c, uint i, State sa, State sb)
{
    float3 ds = (sb.dp - sa.dp) + (qrot(sb.dq, c.rb[i]) - qrot(sa.dq, c.ra[i]));
    return dot(ds, c.normal) + c.base_sep[i];
}

// box3d b3PushContacts: non-penetration with the soft bias, no friction. Only the state block
// (impulses) is written back.
[Job("solve")]
[Phase("substep")]
[Without("Dormant")]
[Colored("ContactPair.a,ContactPair.b")]
[After("joint_solve")]
void solve([Field("ContactPair.a")] uint64_t a, [Field("Manifold.k0")] float4x4 k0, [Field("Manifold.k1")] float4x4 k1,
           [Field("Manifold.k2")] float4x4 k2, [Field("Manifold.k3")] float4x4 k3, [Field("Manifold.k4")] float4x4 k4,
           [Field("Manifold.state")] inout float4x4 state, RWLookup<Body> bodies, Frame frame)
{
    Con c = unpack(k0, k1, k2, k3, k4);
    if (c.points == 0u || c.inactive)
        return;
    bool da, db;
    State sa = load_state(bodies, c.ref_a, da);
    State sb = load_state(bodies, c.ref_b, db);
    Soft soft = contact_soft(frame, c.m_a == 0.0 || c.m_b == 0.0); // statics and kinematic bodies: stiffer
    float inv_h = 1.0 / substep(frame);
    float3 n = c.normal;
    float4 impulse = state[0];
    for (uint i = 0u; i < c.points; ++i)
    {
        float3 pa = c.ra[i];
        float3 pb = c.rb[i];
        float s = separation(c, i, sa, sb);
        float bias, mass_scale, impulse_scale;
        if (s > 0.0)
        {
            bias = s * inv_h; // speculative
            mass_scale = 1.0;
            impulse_scale = 0.0;
        }
        else
        {
            bias = max(soft.mass_scale * soft.bias_rate * s, -CONTACT_SPEED);
            mass_scale = soft.mass_scale;
            impulse_scale = soft.impulse_scale;
        }
        float vn = dot((sb.v + cross(sb.w, pb)) - (sa.v + cross(sa.w, pa)), n);
        float delta = -c.normal_mass[i] * (mass_scale * vn + bias) - impulse_scale * impulse[i];
        float next = max(impulse[i] + delta, 0.0);
        delta = next - impulse[i];
        impulse[i] = next;
        float3 p = delta * n;
        sa.v -= c.m_a * p;
        sa.w -= mul(c.i_a, cross(pa, p));
        sb.v += c.m_b * p;
        sb.w += mul(c.i_b, cross(pb, p));
    }
    state[0] = impulse;
    if (da)
        store_state(bodies, c.ref_a, sa);
    if (db)
        store_state(bodies, c.ref_b, sb);
}

[Job("integrate_positions")]
[Phase("substep")]
[Without("Sleeping")]
[After("solve")]
void integrate_positions([Field("Body.state")] inout float4x4 b, Frame frame)
{
    float h = substep(frame);
    float3 v = b[0].xyz;
    float3 w = b[1].xyz;
    if (dot(v, v) > MAX_LINEAR_SPEED * MAX_LINEAR_SPEED)
        v *= MAX_LINEAR_SPEED / length(v);
    float max_w = MAX_ROTATION / h;
    if (dot(w, w) > max_w * max_w)
        w *= max_w / length(w);
    b[0].xyz = v;
    b[1].xyz = w;
    b[2].xyz += h * v;
    b[3] = integrate_rotation(b[3], h * w);
}

// box3d b3SolveContacts: rigid normal impulses (speculative only), twist and central friction
[Job("relax")]
[Phase("substep")]
[Without("Dormant")]
[Colored("ContactPair.a,ContactPair.b")]
[After("joint_relax")]
void relax([Field("ContactPair.a")] uint64_t a, [Field("Manifold.k0")] float4x4 k0, [Field("Manifold.k1")] float4x4 k1,
           [Field("Manifold.k2")] float4x4 k2, [Field("Manifold.k3")] float4x4 k3, [Field("Manifold.k4")] float4x4 k4,
           [Field("Manifold.state")] inout float4x4 state, RWLookup<Body> bodies, Frame frame)
{
    Con c = unpack(k0, k1, k2, k3, k4);
    if (c.points == 0u || c.inactive)
        return;
    bool da, db;
    State sa = load_state(bodies, c.ref_a, da);
    State sb = load_state(bodies, c.ref_b, db);
    float inv_h = 1.0 / substep(frame);
    float3 n = c.normal;
    float4 impulse = state[0];
    float4 total_impulse = state[2];
    float2 friction_impulse = state[1].xy;
    float twist_impulse = state[1].z;
    float total = 0.0;
    float twist_limit = 0.0;
    for (uint i = 0u; i < c.points; ++i)
    {
        float3 pa = c.ra[i];
        float3 pb = c.rb[i];
        float s = separation(c, i, sa, sb);
        float bias = s > 0.0 ? s * inv_h : 0.0;
        float vn = dot((sb.v + cross(sb.w, pb)) - (sa.v + cross(sa.w, pa)), n);
        float delta = -c.normal_mass[i] * (vn + bias);
        float next = max(impulse[i] + delta, 0.0);
        delta = next - impulse[i];
        impulse[i] = next;
        total_impulse[i] += next;
        total += next;
        twist_limit += c.lever[i] * next;
        float3 p = delta * n;
        sa.v -= c.m_a * p;
        sa.w -= mul(c.i_a, cross(pa, p));
        sb.v += c.m_b * p;
        sb.w += mul(c.i_b, cross(pb, p));
    }
    // central twist friction
    {
        float speed = dot(n, sb.w - sa.w);
        float max_impulse = c.friction * twist_limit;
        float old = twist_impulse;
        twist_impulse = clamp(old - c.twist_mass * speed, -max_impulse, max_impulse);
        float3 p = (twist_impulse - old) * n;
        sa.w -= mul(c.i_a, p);
        sb.w += mul(c.i_b, p);
    }
    // central friction
    {
        float3 t1 = c.tangent1;
        float3 t2 = cross(t1, n);
        float3 vr = (sb.v + cross(sb.w, c.center_b)) - (sa.v + cross(sa.w, c.center_a));
        float2 vt = float2(dot(vr, t1), dot(vr, t2));
        float3 tm = c.tangent_mass;
        float2 dlt = -float2(tm.x * vt.x + tm.z * vt.y, tm.z * vt.x + tm.y * vt.y);
        float2 next = friction_impulse + dlt;
        float max_impulse = c.friction * total;
        float l2 = dot(next, next);
        if (l2 > max_impulse * max_impulse)
            next *= max_impulse / sqrt(l2);
        dlt = next - friction_impulse;
        friction_impulse = next;
        float3 p = dlt.x * t1 + dlt.y * t2;
        sa.v -= c.m_a * p;
        sa.w -= mul(c.i_a, cross(c.center_a, p));
        sb.v += c.m_b * p;
        sb.w += mul(c.i_b, cross(c.center_b, p));
    }
    state[0] = impulse;
    state[1] = float4(friction_impulse, twist_impulse, 0.0);
    state[2] = total_impulse;
    if (da)
        store_state(bodies, c.ref_a, sa);
    if (db)
        store_state(bodies, c.ref_b, sb);
}

// ---- end of step -------------------------------------------------------------------------------
// box3d b3ApplyRestitution: Poisson kinetic restitution for points that approached faster than
// the threshold and were compressed; never adds energy
[Job("restitution")]
[Phase("finish")]
[Without("Dormant")]
[Colored("ContactPair.a,ContactPair.b")]
void restitution([Field("ContactPair.a")] uint64_t a, [Field("Manifold.k0")] float4x4 k0, [Field("Manifold.k1")] float4x4 k1,
                 [Field("Manifold.k2")] float4x4 k2, [Field("Manifold.k3")] float4x4 k3, [Field("Manifold.k4")] float4x4 k4,
                 [Field("Manifold.state")] inout float4x4 state, [Field("Manifold.restitution")] float e, RWLookup<Body> bodies, Frame frame)
{
    Con c = unpack(k0, k1, k2, k3, k4);
    if (c.points == 0u || c.inactive || e == 0.0)
        return;
    bool da, db;
    State sa = load_state(bodies, c.ref_a, da);
    State sb = load_state(bodies, c.ref_b, db);
    float inv_h = 1.0 / substep(frame);
    float3 n = c.normal;
    float4 impulse = state[0];
    float4 total = state[2];
    float4 bounce = state[3];
    for (uint i = 0u; i < c.points; ++i)
    {
        float3 pa = c.ra[i];
        float3 pb = c.rb[i];
        float compression = total[i] - bounce[i];
        bool armed = c.rel_vel[i] < -RESTITUTION_THRESHOLD && compression > 0.0;
        float bias;
        if (armed)
            bias = e * c.rel_vel[i];
        else
        {
            float s = separation(c, i, sa, sb);
            bias = s > 0.0 ? s * inv_h : 0.0;
        }
        float vn = dot((sb.v + cross(sb.w, pb)) - (sa.v + cross(sa.w, pa)), n);
        float delta = -c.normal_mass[i] * (vn + bias);
        float next = max(impulse[i] + delta, 0.0);
        delta = next - impulse[i];
        float approach = min(max(-c.normal_mass[i] * vn, 0.0), max(delta, 0.0));
        if (armed)
        {
            float allowance = e * (compression + approach) - bounce[i];
            delta = min(delta, approach + max(allowance, 0.0));
        }
        impulse[i] += delta;
        bounce[i] += delta - approach;
        total[i] += delta;
        float3 p = delta * n;
        sa.v -= c.m_a * p;
        sa.w -= mul(c.i_a, cross(pa, p));
        sb.v += c.m_b * p;
        sb.w += mul(c.i_b, cross(pb, p));
    }
    state[0] = impulse;
    state[2] = total;
    state[3] = bounce;
    if (da)
        store_state(bodies, c.ref_a, sa);
    if (db)
        store_state(bodies, c.ref_b, sb);
}

[Job("finalize")]
[Phase("finish")]
[Without("Sleeping")]
[After("restitution")]
void finalize([Field("Body.state")] inout float4x4 b, [Field("Transform.pos")] inout float3 pos, [Field("Transform.rot")] inout float4 rot,
              [Component("Mass")] inout Mass ms, [Field("Collider.shape")] uint shape, [Field("Collider.extent")] float3 e, Region_static statics,
              [Field("Collider.radius")] float radius, Lookup<Hull> hull_refs, Asset<HullPoint> hull_points, [Handle] uint64_t me, Global<PhysicsWorld> world)
{
    float max_static_radius = world.value().max_static_radius;
    Hulls hulls = Hulls(hull_refs, hull_points);
    // continuous collision (P3d-P3e, box3d: non-bullet bodies against statics): a body that moved
    // more than half its core (inscribed radius) this step sweeps its whole shape against the
    // statics, and the step is cut at the first one it would end more than a quarter core inside
    // (shallower overlaps are the contacts' job, and stopping a body early pulls on its joints;
    // after box2d's minimal clipping). The velocity is kept; the contact found next step stops it.
    float3 dp = b[2].xyz;
    HullShape own;
    own.count = 0u;
    own.inner = 0.0;
    if (shape == SHAPE_HULL)
        hulls.get(me, own);
    float core = shape == SHAPE_BOX ? min(e.x, min(e.y, e.z)) : shape == SHAPE_HULL ? own.inner : e.x;
    float len = length(dp);
    if (len > 0.5 * core && ms.inv_mass > 0.0) // kinematic bodies go where they are moved
    {
        float3 d = dp / len;
        RayHit h;
        if (shape == SHAPE_SPHERE || shape == SHAPE_CAPSULE)
        {
            float3 a0 = pos;
            float3 a1 = pos;
            if (shape == SHAPE_CAPSULE)
                capsule_segment(pos, rot, e.y, a0, a1);
            h = cast_statics(statics, hulls, a0, a1, e.x, d, len, SLOP, max_static_radius, 0xFFFFFFFFu);
        }
        else
            h = cast_statics_proxy(statics, hulls, make_proxy(pos, rot, shape, e, own), pos, radius, d, len, SLOP, max_static_radius, 0xFFFFFFFFu);
        // t = 0: already touching, the contacts' job
        if (h.hit && h.t > 0.0 && (len - h.t) * -dot(d, h.normal) > SLOP + 0.25 * core)
            dp = d * h.t;
    }
    pos += dp;
    rot = normalize(qmul(b[3], rot));
    b[2] = float4(0.0);
    b[3] = float4(0.0, 0.0, 0.0, 1.0);
    // world inverse inertia R diag(I^-1) R^T
    float3 c0 = qrot(rot, float3(1.0, 0.0, 0.0));
    float3 c1 = qrot(rot, float3(0.0, 1.0, 0.0));
    float3 c2 = qrot(rot, float3(0.0, 0.0, 1.0));
    float3 ii = ms.inv_inertia;
    float3x3 m;
    for (uint r = 0u; r < 3u; ++r)
        for (uint c = 0u; c < 3u; ++c)
            m[r][c] = ii.x * c0[r] * c0[c] + ii.y * c1[r] * c1[c] + ii.z * c2[r] * c2[c];
    ms.inv_inertia_world = m;
}

// ---- sleep (P2, spec 08 §5.4) ------------------------------------------------------------------
// Time each body has been slow; `island` grows with it and is lowered to the minimum over touching
// awake bodies by `propagate`, so it reaches SLEEP_TIME only when the whole island is at rest.
[Job("rest_timers")]
[Phase("finish")]
[Without("Sleeping")]
[After("finalize")]
void rest_timers([Field("Body.state")] float4x4 b, [Field("Collider.radius")] float radius, [Component("Rest")] inout Rest r, Frame frame)
{
    float speed = length(b[0].xyz) + radius * length(b[1].xyz);
    r.timer = speed < SLEEP_SPEED ? r.timer + frame.dt : 0.0;
    r.island = min(r.island + frame.dt, r.timer);
}

// island minimum over touching contacts between awake bodies (Gauss-Seidel over the colors)
[Job("propagate")]
[Phase("islands")]
[Without("Dormant")]
[Colored("ContactPair.a,ContactPair.b")]
void propagate([Field("ContactPair.a")] uint64_t a, [Field("ContactPair.b")] uint64_t b, [Field("Manifold.k0")] float4x4 k0,
               [Field("Manifold.k2")] float4x4 k2, RWLookup<Rest> rest)
{
    if (asuint(k0[0].w) == 0u || asuint(k2[1].z) != 0u)
        return; // not touching, or nothing awake
    Rest ra, rb;
    if (!rest.get(a, ra) || !rest.get(b, rb) || ra.asleep != 0u || rb.asleep != 0u)
        return;
    float m = min(ra.island, rb.island);
    if (ra.island != m)
    {
        ra.island = m;
        rest.set(a, ra);
    }
    if (rb.island != m)
    {
        rb.island = m;
        rest.set(b, rb);
    }
}

// A kinematic body's velocity lasts one step (spec 09 §5): whatever drives it (an animation
// resolver, game code) sets it again before the next narrow phase, so it stops when nothing does.
// Cleared once the step's rest timers and islands have seen it (a moving one keeps bodies awake).
[Job("kinematic_settle")]
[Phase("sleep")]
[With("Kinematic")]
void kinematic_settle([Field("Body.state")] inout float4x4 b)
{
    b[0] = float4(0.0);
    b[1] = float4(0.0);
}

[Job("fall_asleep")]
[Phase("sleep")]
[Without("Sleeping, Kinematic")] // a kinematic body stays awake: it wakes what it touches when it moves

void fall_asleep([Component("Rest")] inout Rest r, [Field("Body.state")] inout float4x4 b, [Handle] uint64_t me,
                 [PerSlot(1)] [RecordWords(0)] WorldCommands world)
{
    if (r.asleep != 0u || r.island < SLEEP_TIME)
        return;
    r.asleep = 1u;
    b[0] = float4(0.0);
    b[1] = float4(0.0);
    world.add(me, COMP_Sleeping);
}

// ---- joints (P3a) ------------------------------------------------------------------------------
static const uint JOINT_SPHERICAL = 0u;
static const uint JOINT_REVOLUTE = 1u;
static const uint JOINT_WELD = 2u;
static const uint JOINT_DISTANCE = 3u;
static const uint JOINT_PRISMATIC = 4u;
static const uint JOINT_WHEEL = 5u;
static const uint JF_LIMIT = 1u;
static const uint JF_MOTOR = 2u;
static const uint JF_SPRING = 4u;
static const uint JF_CONE = 8u;
static const uint JF_TWIST = 16u;
static const uint JF_STEER = 32u;
static const uint JF_STEER_LIMIT = 64u;
static const float JOINT_HERTZ = 60.0;
static const float JOINT_ZETA = 2.0;
static const float PI = 3.14159265;

float4 qconj(float4 q) { return float4(-q.xyz, q.w); }

// twist angle about z (box3d b3GetTwistAngle), swing angle (b3GetSwingAngle)
float twist_angle(float4 q)
{
    float t = q.w < 0.0 ? atan2(-q.z, -q.w) : atan2(q.z, q.w);
    return 2.0 * t;
}
float swing_angle(float4 q) { return 2.0 * atan2(sqrt(q.x * q.x + q.y * q.y), sqrt(q.z * q.z + q.w * q.w)); }

float unwind(float a)
{
    float t = a - 2.0 * PI * round(a / (2.0 * PI));
    return t;
}

// box3d b3DeltaQuatToRotation
float3 delta_rotation(float4 q, float4 target)
{
    float4 s = dot(q, target) < 0.0 ? -q : q;
    float4 diff = target - s;
    return 2.0 * qmul(diff, qconj(s)).xyz;
}

float3x3 skew(float3 r) { return float3x3(float3(0.0, -r.z, r.y), float3(r.z, 0.0, -r.x), float3(-r.y, r.x, 0.0)); }

float3x3 inv3(float3x3 m)
{
    float3 a = m[0];
    float3 b = m[1];
    float3 c = m[2];
    float3 r0 = cross(b, c);
    float3 r1 = cross(c, a);
    float3 r2 = cross(a, b);
    float det = dot(a, r0);
    if (abs(det) < 1e-30)
        return zero3();
    float inv = 1.0 / det;
    // inverse = adjugate / det; the rows of the adjugate's transpose are r0, r1, r2
    return float3x3(float3(r0.x, r1.x, r2.x), float3(r0.y, r1.y, r2.y), float3(r0.z, r1.z, r2.z)) * inv;
}

float det3(float3x3 m) { return dot(m[0], cross(m[1], m[2])); }

// impulse that removes `rhs` (relative point velocity) at anchors rA, rB (box3d b3SolvePointConstraint)
float3 solve_point(float m_a, float m_b, float3x3 i_a, float3x3 i_b, float3 ra, float3 rb, float3 rhs)
{
    float3x3 sa = skew(ra);
    float3x3 sb = skew(rb);
    float3x3 k = float3x3(float3(m_a + m_b, 0.0, 0.0), float3(0.0, m_a + m_b, 0.0), float3(0.0, 0.0, m_a + m_b));
    k = k - mul(sa, mul(i_a, sa)) - mul(sb, mul(i_b, sb));
    return mul(inv3(k), rhs);
}

Soft joint_soft(Frame frame)
{
    float h = substep(frame);
    return make_soft(min(JOINT_HERTZ, 0.25 / h), JOINT_ZETA, h);
}

[Job("joint_prepare")]
[Phase("narrow")]
void joint_prepare([Field("JointPair.a")] uint64_t a, [Field("JointPair.b")] uint64_t b, [Component("Joint")] Joint j,
                   [Component("JointSolve")] inout JointSolve s, Lookup<Transform> xf, Lookup<Mass> mass, Lookup<Body> body,
                   Lookup<Rest> rest, [PerSlot(4)] [RecordWords(4)] WorldCommands world)
{
    Transform ta, tb;
    if (!xf.get(a, ta) || !xf.get(b, tb))
    {
        s.inactive = 1u; // a body is gone (despawning joints is the owner's business)
        return;
    }
    // sleep: a joint keeps its bodies in one island; it wakes a sleeping body joined to an awake one
    Rest ra_, rb_;
    bool has_ra = rest.get(a, ra_);
    bool has_rb = rest.get(b, rb_);
    bool awake_a = has_ra && ra_.asleep == 0u;
    bool awake_b = has_rb && rb_.asleep == 0u;
    Rest woken;
    woken.timer = 0.0;
    woken.island = 0.0;
    woken.asleep = 0u;
    // a joint with a running motor wakes both bodies (box3d wakes a joint when its motor changes;
    // here the game just writes Joint.motor_speed)
    bool driven = (j.flags & JF_MOTOR) != 0u && j.motor_speed != 0.0;
    if (has_ra && !awake_a && (awake_b || driven))
    {
        world.remove(a, COMP_Sleeping);
        world.add_value(a, woken);
        awake_a = true;
    }
    if (has_rb && !awake_b && (awake_a || driven))
    {
        world.remove(b, COMP_Sleeping);
        world.add_value(b, woken);
        awake_b = true;
    }
    s.inactive = (awake_a || awake_b) ? 0u : 1u;
    if (s.inactive != 0u)
        return;
    Mass ma, mb;
    bool da = awake_a && mass.get(a, ma) && ma.inv_mass > 0.0;
    bool db = awake_b && mass.get(b, mb) && mb.inv_mass > 0.0;
    s.inv_mass_a = da ? ma.inv_mass : 0.0;
    s.inv_mass_b = db ? mb.inv_mass : 0.0;
    s.inv_ia = da ? ma.inv_inertia_world : zero3();
    s.inv_ib = db ? mb.inv_inertia_world : zero3();
    // kinematic bodies: their motion counts, their inverse mass is zero
    s.ref_a = awake_a && body.has(a) && (da || ma.inv_mass == 0.0) ? body.resolve(a) : uint3(FAB_NO_REF, 0u, 0u);
    s.ref_b = awake_b && body.has(b) && (db || mb.inv_mass == 0.0) ? body.resolve(b) : uint3(FAB_NO_REF, 0u, 0u);
    s.fa_q = qmul(ta.rot, j.frame_a_rot);
    s.fa_p = qrot(ta.rot, j.frame_a_pos);
    s.fb_q = qmul(tb.rot, j.frame_b_rot);
    s.fb_p = qrot(tb.rot, j.frame_b_pos);
    s.delta_center = tb.pos - ta.pos;
    float3x3 isum = s.inv_ia + s.inv_ib;
    if (j.kind == JOINT_REVOLUTE)
    {
        float3 z = qrot(s.fa_q, float3(0.0, 0.0, 1.0));
        float k = dot(z, mul(isum, z));
        s.axis = z;
        s.axial_mass = k > 0.0 ? 1.0 / k : 0.0;
        float4 qb = dot(s.fa_q, s.fb_q) < 0.0 ? -s.fb_q : s.fb_q;
        float4 rel = qmul(qconj(s.fa_q), qb);
        s.perp_x = 0.5 * qrot(s.fa_q, rel.w * float3(1.0, 0.0, 0.0) + cross(rel.xyz, float3(1.0, 0.0, 0.0)));
        s.perp_y = 0.5 * qrot(s.fa_q, rel.w * float3(0.0, 1.0, 0.0) + cross(rel.xyz, float3(0.0, 1.0, 0.0)));
    }
    else if (j.kind == JOINT_SPHERICAL)
    {
        float3 cone_axis = qrot(s.fa_q, float3(0.0, 0.0, 1.0));
        float3 twist_axis = qrot(s.fb_q, float3(0.0, 0.0, 1.0));
        float3 c = cross(cone_axis, twist_axis);
        float lc = length(c);
        float3 swing = lc > 1e-6 ? c / lc : perp(cone_axis);
        float k = dot(swing, mul(isum, swing));
        s.axis = swing;
        s.axial_mass = k > 0.0 ? 1.0 / k : 0.0; // swing mass
        float4 rel = qmul(qconj(s.fa_q), s.fb_q);
        float tan_half = sqrt((rel.x * rel.x + rel.y * rel.y) / max(rel.z * rel.z + rel.w * rel.w, 1e-12));
        float3 pa = cross(swing, cone_axis);
        s.twist_jac = cone_axis + tan_half * pa;
        float kt = dot(s.twist_jac, mul(isum, s.twist_jac));
        s.twist_mass = kt > 0.0 ? 1.0 / kt : 0.0;
    }
    else if (j.kind == JOINT_WELD || j.kind == JOINT_PRISMATIC)
    {
        s.rot_mass = abs(det3(isum)) > 1e-30 ? inv3(isum) : zero3();
    }
    else if (j.kind == JOINT_DISTANCE)
    {
        float3 d = s.delta_center + s.fb_p - s.fa_p;
        float l = length(d);
        s.axis = l > 1e-6 ? d / l : float3(0.0, 1.0, 0.0);
        float3 rna = cross(s.fa_p, s.axis);
        float3 rnb = cross(s.fb_p, s.axis);
        float k = s.inv_mass_a + s.inv_mass_b + dot(rna, mul(s.inv_ia, rna)) + dot(rnb, mul(s.inv_ib, rnb));
        s.axial_mass = k > 0.0 ? 1.0 / k : 0.0;
    }
}

void apply_linear(JointSolve s, float3 ra, float3 rb, float3 p, inout State sa, inout State sb)
{
    sa.v -= s.inv_mass_a * p;
    sa.w -= mul(s.inv_ia, cross(ra, p));
    sb.v += s.inv_mass_b * p;
    sb.w += mul(s.inv_ib, cross(rb, p));
}

void warm_basic(Joint j, JointSolve s, inout State sa, inout State sb)
{
    float3 ra = qrot(sa.dq, s.fa_p);
    float3 rb = qrot(sb.dq, s.fb_p);
    float3 angular = float3(0.0);
    float3 linear = s.linear_impulse;
    if (j.kind == JOINT_REVOLUTE)
    {
        float axial = s.spring_impulse + s.motor_impulse + s.lower_impulse - s.upper_impulse;
        angular = s.perp_impulse.x * s.perp_x + s.perp_impulse.y * s.perp_y + axial * s.axis;
    }
    else if (j.kind == JOINT_SPHERICAL)
        angular = (s.lower_impulse - s.upper_impulse) * s.twist_jac - s.swing_impulse * s.axis;
    else if (j.kind == JOINT_WELD)
        angular = s.angular_impulse;
    else
    {
        float3 d = s.delta_center + (sb.dp - sa.dp) + rb - ra;
        float l = length(d);
        float3 u = l > 1e-6 ? d / l : s.axis;
        linear = (s.spring_impulse + s.lower_impulse - s.upper_impulse + s.motor_impulse) * u;
    }
    sa.v -= s.inv_mass_a * linear;
    sa.w -= mul(s.inv_ia, cross(ra, linear) + angular);
    sb.v += s.inv_mass_b * linear;
    sb.w += mul(s.inv_ib, cross(rb, linear) + angular);
}

// ---- prismatic and wheel joints (P3c, box3d b3PrismaticJoint / b3WheelJoint) -------------------
// Both keep B's anchor on frame A's x axis (point-to-line). Prismatic: rotation locked, translation
// along x with limit, motor and spring. Wheel: x is the suspension (spring, limits), the wheel spins
// about frame B's z (spin motor), steering turns it about x (spring to a target angle, limits).

// velocity of B's anchor relative to the point of A under it (A's arm rad = ra + d)
float3 rel_velocity(State sa, State sb, float3 rad, float3 rb) { return (sb.v + cross(sb.w, rb)) - (sa.v + cross(sa.w, rad)); }

void apply_impulse(JointSolve s, float3 p, float3 la, float3 lb, inout State sa, inout State sb)
{
    sa.v -= s.inv_mass_a * p;
    sa.w -= mul(s.inv_ia, la);
    sb.v += s.inv_mass_b * p;
    sb.w += mul(s.inv_ib, lb);
}

void apply_angular(JointSolve s, float3 l, inout State sa, inout State sb)
{
    sa.w -= mul(s.inv_ia, l);
    sb.w += mul(s.inv_ib, l);
}

// effective mass of a linear row with angular arms sax (A) and sbx (B)
float row_mass(JointSolve s, float3 sax, float3 sbx)
{
    float k = s.inv_mass_a + s.inv_mass_b + dot(sax, mul(s.inv_ia, sax)) + dot(sbx, mul(s.inv_ib, sbx));
    return k > 0.0 ? 1.0 / k : 0.0;
}

float row_mass_angular(JointSolve s, float3 axis)
{
    float k = dot(axis, mul(s.inv_ia + s.inv_ib, axis));
    return k > 0.0 ? 1.0 / k : 0.0;
}

// point-to-line: B's anchor on A's x axis, a 2x2 block over A's y and z
void solve_line(inout JointSolve s, float3 d, float3 rad, float3 rb, float3 ay, float3 az, bool use_bias, Soft soft, inout State sa,
                inout State sb)
{
    float2 bias = float2(0.0);
    float mass_scale = 1.0;
    float impulse_scale = 0.0;
    if (use_bias)
    {
        bias = soft.bias_rate * float2(dot(ay, d), dot(az, d));
        mass_scale = soft.mass_scale;
        impulse_scale = soft.impulse_scale;
    }
    float3 vrel = rel_velocity(sa, sb, rad, rb);
    float3 say = cross(rad, ay);
    float3 sby = cross(rb, ay);
    float3 saz = cross(rad, az);
    float3 sbz = cross(rb, az);
    float m = s.inv_mass_a + s.inv_mass_b;
    float kyy = m + dot(say, mul(s.inv_ia, say)) + dot(sby, mul(s.inv_ib, sby));
    float kyz = dot(say, mul(s.inv_ia, saz)) + dot(sby, mul(s.inv_ib, sbz));
    float kzz = m + dot(saz, mul(s.inv_ia, saz)) + dot(sbz, mul(s.inv_ib, sbz));
    float2 rhs = float2(dot(ay, vrel), dot(az, vrel)) + bias;
    float det = kyy * kzz - kyz * kyz;
    float2 sol = det != 0.0 ? float2(kzz * rhs.x - kyz * rhs.y, kyy * rhs.y - kyz * rhs.x) / det : float2(0.0);
    float2 delta = -mass_scale * sol - impulse_scale * s.line_impulse;
    s.line_impulse += delta;
    apply_impulse(s, delta.x * ay + delta.y * az, delta.x * say + delta.y * saz, delta.x * sby + delta.y * sbz, sa, sb);
}

// lower and upper limit rows on the linear axis (translation t)
void solve_linear_limits(inout JointSolve s, float t, float lower, float upper, float mass_, float3 ax, float3 sax, float3 sbx, float3 rad,
                         float3 rb, bool use_bias, Soft soft, float inv_h, inout State sa, inout State sb)
{
    float lo = s.lower_impulse;
    float dl = limit_row(t - lower, dot(ax, rel_velocity(sa, sb, rad, rb)), mass_, lo, use_bias, soft, inv_h);
    s.lower_impulse = lo;
    apply_impulse(s, dl * ax, dl * sax, dl * sbx, sa, sb);
    float up = s.upper_impulse;
    float du = limit_row(upper - t, -dot(ax, rel_velocity(sa, sb, rad, rb)), mass_, up, use_bias, soft, inv_h);
    s.upper_impulse = up;
    apply_impulse(s, -du * ax, -du * sax, -du * sbx, sa, sb);
}

void warm_prismatic(JointSolve s, inout State sa, inout State sb)
{
    float3 ra = qrot(sa.dq, s.fa_p);
    float3 rb = qrot(sb.dq, s.fb_p);
    float3 d = s.delta_center + (sb.dp - sa.dp) + rb - ra;
    float3 rad = ra + d;
    float4 quat_a = qmul(sa.dq, s.fa_q);
    float3 ax = qrot(quat_a, float3(1.0, 0.0, 0.0));
    float3 ay = qrot(quat_a, float3(0.0, 1.0, 0.0));
    float3 az = qrot(quat_a, float3(0.0, 0.0, 1.0));
    float axial = s.spring_impulse + s.motor_impulse + s.lower_impulse - s.upper_impulse;
    float2 l = s.line_impulse;
    float3 p = axial * ax + l.x * ay + l.y * az;
    float3 la = axial * cross(rad, ax) + l.x * cross(rad, ay) + l.y * cross(rad, az) + s.angular_impulse;
    float3 lb = axial * cross(rb, ax) + l.x * cross(rb, ay) + l.y * cross(rb, az) + s.angular_impulse;
    apply_impulse(s, p, la, lb, sa, sb);
}

void solve_prismatic(Joint j, inout JointSolve s, inout State sa, inout State sb, float4 quat_a, float4 rel, float3 ra, float3 rb, float h,
                     Soft soft, bool use_bias, bool fixed_rotation)
{
    float inv_h = 1.0 / h;
    float3 d = s.delta_center + (sb.dp - sa.dp) + rb - ra;
    float3 rad = ra + d;
    float3 ax = qrot(quat_a, float3(1.0, 0.0, 0.0));
    float3 ay = qrot(quat_a, float3(0.0, 1.0, 0.0));
    float3 az = qrot(quat_a, float3(0.0, 0.0, 1.0));
    float3 sax = cross(rad, ax);
    float3 sbx = cross(rb, ax);
    float t = dot(d, ax);
    float mass_ = row_mass(s, sax, sbx); // fresh: box3d saw divergence under stress otherwise
    if ((j.flags & JF_SPRING) != 0u && j.hertz > 0.0)
    {
        Soft sp = make_soft(j.hertz, j.damping, h);
        float cdot = dot(ax, rel_velocity(sa, sb, rad, rb));
        float delta = -sp.mass_scale * mass_ * (cdot + sp.bias_rate * (t - j.target)) - sp.impulse_scale * s.spring_impulse;
        s.spring_impulse += delta;
        apply_impulse(s, delta * ax, delta * sax, delta * sbx, sa, sb);
    }
    if ((j.flags & JF_MOTOR) != 0u)
    {
        float cdot = dot(ax, rel_velocity(sa, sb, rad, rb)) - j.motor_speed;
        float old = s.motor_impulse;
        float max_i = h * j.max_motor;
        s.motor_impulse = clamp(old - mass_ * cdot, -max_i, max_i);
        float delta = s.motor_impulse - old;
        apply_impulse(s, delta * ax, delta * sax, delta * sbx, sa, sb);
    }
    if ((j.flags & JF_LIMIT) != 0u)
        solve_linear_limits(s, t, j.lower, j.upper, mass_, ax, sax, sbx, rad, rb, use_bias, soft, inv_h, sa, sb);
    if (!fixed_rotation)
    {
        float3 bias = float3(0.0);
        float mass_scale = 1.0;
        float impulse_scale = 0.0;
        if (use_bias)
        {
            bias = -soft.bias_rate * qrot(quat_a, delta_rotation(rel, float4(0.0, 0.0, 0.0, 1.0)));
            mass_scale = soft.mass_scale;
            impulse_scale = soft.impulse_scale;
        }
        float3 impulse = -mass_scale * mul(s.rot_mass, sb.w - sa.w + bias) - impulse_scale * s.angular_impulse;
        s.angular_impulse += impulse;
        apply_angular(s, impulse, sa, sb);
    }
    solve_line(s, d, rad, rb, ay, az, use_bias, soft, sa, sb);
}

// steering: angle of B's spin axis about A's x, and the axis its rate is measured on (box3d)
float steer_angle(float3 ay, float3 az, float3 bz, out float3 axis)
{
    float cs = dot(bz, az);
    float ss = -dot(bz, ay);
    float den = cs * cs + ss * ss;
    den = den > 0.0 ? 1.0 / den : 0.0;
    axis = den * cross(bz, -cs * ay - ss * az);
    return atan2(ss, cs);
}

// revolute-style collinearity axes (B may turn relative to A only about z)
void collinear_axes(float4 quat_a, float4 rel, out float3 px, out float3 py)
{
    px = 0.5 * qrot(quat_a, rel.w * float3(1.0, 0.0, 0.0) + cross(rel.xyz, float3(1.0, 0.0, 0.0)));
    py = 0.5 * qrot(quat_a, rel.w * float3(0.0, 1.0, 0.0) + cross(rel.xyz, float3(0.0, 1.0, 0.0)));
}

void warm_wheel(Joint j, JointSolve s, inout State sa, inout State sb)
{
    float3 ra = qrot(sa.dq, s.fa_p);
    float3 rb = qrot(sb.dq, s.fb_p);
    float3 d = s.delta_center + (sb.dp - sa.dp) + rb - ra;
    float3 rad = ra + d;
    float4 quat_a = qmul(sa.dq, s.fa_q);
    float4 quat_b = qmul(sb.dq, s.fb_q);
    if (dot(quat_a, quat_b) < 0.0)
        quat_b = -quat_b;
    float3 ax = qrot(quat_a, float3(1.0, 0.0, 0.0));
    float3 ay = qrot(quat_a, float3(0.0, 1.0, 0.0));
    float3 az = qrot(quat_a, float3(0.0, 0.0, 1.0));
    float3 bz = qrot(quat_b, float3(0.0, 0.0, 1.0));
    float susp = s.spring_impulse + s.lower_impulse - s.upper_impulse;
    float2 l = s.line_impulse;
    float3 p = susp * ax + l.x * ay + l.y * az;
    float3 la = susp * cross(rad, ax) + l.x * cross(rad, ay) + l.y * cross(rad, az);
    float3 lb = susp * cross(rb, ax) + l.x * cross(rb, ay) + l.y * cross(rb, az);
    float3 angular;
    if ((j.flags & JF_STEER) != 0u)
    {
        float3 steer_axis;
        steer_angle(ay, az, bz, steer_axis);
        float steer = s.steer_impulse.x + s.steer_impulse.y - s.steer_impulse.z;
        angular = s.perp_impulse.x * cross(bz, ax) + s.motor_impulse * bz + steer * steer_axis;
    }
    else
    {
        float3 px, py;
        collinear_axes(quat_a, qmul(qconj(quat_a), quat_b), px, py);
        angular = s.perp_impulse.x * px + s.perp_impulse.y * py + s.motor_impulse * bz;
    }
    apply_impulse(s, p, la + angular, lb + angular, sa, sb);
}

void solve_wheel(Joint j, inout JointSolve s, inout State sa, inout State sb, float4 quat_a, float4 quat_b, float4 rel, float3 ra, float3 rb,
                 float h, Soft soft, bool use_bias, bool fixed_rotation)
{
    float inv_h = 1.0 / h;
    float3 d = s.delta_center + (sb.dp - sa.dp) + rb - ra;
    float3 rad = ra + d;
    float3 ax = qrot(quat_a, float3(1.0, 0.0, 0.0));
    float3 ay = qrot(quat_a, float3(0.0, 1.0, 0.0));
    float3 az = qrot(quat_a, float3(0.0, 0.0, 1.0));
    float3 bz = qrot(quat_b, float3(0.0, 0.0, 1.0));
    float3 sax = cross(rad, ax);
    float3 sbx = cross(rb, ax);
    float t = dot(ax, d);
    float3 steer_axis;
    float angle = steer_angle(ay, az, bz, steer_axis);
    bool steer = (j.flags & JF_STEER) != 0u;

    // spin motor (drive and brake)
    if ((j.flags & JF_MOTOR) != 0u && !fixed_rotation)
    {
        float cdot = dot(sb.w - sa.w, bz) - j.motor_speed;
        float old = s.motor_impulse;
        float max_i = h * j.max_motor;
        s.motor_impulse = clamp(old - row_mass_angular(s, bz) * cdot, -max_i, max_i);
        apply_angular(s, (s.motor_impulse - old) * bz, sa, sb);
    }
    float mass_ = row_mass(s, sax, sbx);
    // suspension spring: a real spring, applied in relax too
    if ((j.flags & JF_SPRING) != 0u && j.hertz > 0.0)
    {
        Soft sp = make_soft(j.hertz, j.damping, h);
        float cdot = dot(ax, rel_velocity(sa, sb, rad, rb));
        float delta = -sp.mass_scale * mass_ * (cdot + sp.bias_rate * (t - j.target)) - sp.impulse_scale * s.spring_impulse;
        s.spring_impulse += delta;
        apply_impulse(s, delta * ax, delta * sax, delta * sbx, sa, sb);
    }
    // steering: a spring to the target angle (torque bounded by max_steer), then limits
    if (steer && !fixed_rotation)
    {
        float steer_mass = row_mass_angular(s, steer_axis);
        float3 imp = s.steer_impulse;
        {
            Soft sp = make_soft(j.steer_hertz, j.steer_damping, h);
            float c = unwind(angle - j.steer_angle);
            float cdot = dot(steer_axis, sb.w - sa.w);
            float old = imp.x;
            float max_i = h * j.max_steer;
            imp.x = clamp(old - sp.mass_scale * steer_mass * (cdot + sp.bias_rate * c) - sp.impulse_scale * old, -max_i, max_i);
            apply_angular(s, (imp.x - old) * steer_axis, sa, sb);
        }
        if ((j.flags & JF_STEER_LIMIT) != 0u)
        {
            float lo = imp.y;
            float dl = limit_row(angle - j.steer_lower, dot(steer_axis, sb.w - sa.w), steer_mass, lo, use_bias, soft, inv_h);
            imp.y = lo;
            apply_angular(s, dl * steer_axis, sa, sb);
            float up = imp.z;
            float du = limit_row(j.steer_upper - angle, dot(steer_axis, sa.w - sb.w), steer_mass, up, use_bias, soft, inv_h);
            imp.z = up;
            apply_angular(s, -du * steer_axis, sa, sb);
        }
        s.steer_impulse = imp;
    }
    if ((j.flags & JF_LIMIT) != 0u)
        solve_linear_limits(s, t, j.lower, j.upper, mass_, ax, sax, sbx, rad, rb, use_bias, soft, inv_h, sa, sb);
    // collinearity: the spin axis stays perpendicular to the suspension (steering: one row) or
    // fixed in A (no steering: two rows, as in the revolute joint)
    if (!fixed_rotation)
    {
        float mass_scale = use_bias ? soft.mass_scale : 1.0;
        float impulse_scale = use_bias ? soft.impulse_scale : 0.0;
        if (steer)
        {
            float bias = use_bias ? soft.bias_rate * dot(ax, bz) : 0.0;
            float3 u = cross(bz, ax);
            float delta = -mass_scale * row_mass_angular(s, u) * (dot(sb.w - sa.w, u) + bias) - impulse_scale * s.perp_impulse.x;
            s.perp_impulse.x += delta;
            apply_angular(s, delta * u, sa, sb);
        }
        else
        {
            float2 bias = use_bias ? soft.bias_rate * rel.xy : float2(0.0);
            float3 px, py;
            collinear_axes(quat_a, rel, px, py);
            float3x3 isum = s.inv_ia + s.inv_ib;
            float kxx = dot(px, mul(isum, px));
            float kyy = dot(py, mul(isum, py));
            float kxy = dot(px, mul(isum, py));
            float det = kxx * kyy - kxy * kxy;
            float3 wrel = sb.w - sa.w;
            float2 rhs = float2(dot(wrel, px), dot(wrel, py)) + bias;
            float2 sol = det != 0.0 ? float2(kyy * rhs.x - kxy * rhs.y, kxx * rhs.y - kxy * rhs.x) / det : float2(0.0);
            float2 delta = -mass_scale * sol - impulse_scale * s.perp_impulse;
            s.perp_impulse += delta;
            apply_angular(s, delta.x * px + delta.y * py, sa, sb);
        }
    }
    solve_line(s, d, rad, rb, ay, az, use_bias, soft, sa, sb);
}

[Job("joint_warm_start")]
[Phase("substep")]
[Colored("JointPair.a,JointPair.b")]
[After("integrate_velocities")]
void joint_warm_start([Field("JointPair.a")] uint64_t a, [Component("Joint")] Joint j, [Component("JointSolve")] JointSolve s,
                      RWLookup<Body> bodies)
{
    if (s.inactive != 0u)
        return;
    bool da, db;
    State sa = load_state(bodies, s.ref_a, da);
    State sb = load_state(bodies, s.ref_b, db);
    if (j.kind == JOINT_PRISMATIC)
        warm_prismatic(s, sa, sb);
    else if (j.kind == JOINT_WHEEL)
        warm_wheel(j, s, sa, sb);
    else
        warm_basic(j, s, sa, sb);
    if (da)
        store_state(bodies, s.ref_a, sa);
    if (db)
        store_state(bodies, s.ref_b, sb);
}

// one limit row along `axis` (angular): lower (sign 1) or upper (sign -1) bound; returns the impulse change
float limit_row(float c, float cdot, float mass, inout float accumulated, bool use_bias, Soft soft, float inv_h)
{
    float bias = 0.0;
    float mass_scale = 1.0;
    float impulse_scale = 0.0;
    if (c > 0.0)
        bias = c * inv_h; // speculative
    else if (use_bias)
    {
        bias = soft.bias_rate * c;
        mass_scale = soft.mass_scale;
        impulse_scale = soft.impulse_scale;
    }
    float old = accumulated;
    float delta = max(-mass_scale * mass * (cdot + bias) - impulse_scale * old, -old);
    accumulated = old + delta;
    return delta;
}

void solve_joint(Joint j, inout JointSolve s, inout State sa, inout State sb, Frame frame, bool use_bias)
{
    float h = substep(frame);
    float inv_h = 1.0 / h;
    Soft soft = joint_soft(frame);
    float3x3 i_a = s.inv_ia;
    float3x3 i_b = s.inv_ib;
    float3x3 isum = i_a + i_b;
    bool fixed_rotation = abs(det3(isum)) < 1e-30;
    float4 quat_a = qmul(sa.dq, s.fa_q);
    float4 quat_b = qmul(sb.dq, s.fb_q);
    if (j.kind != JOINT_SPHERICAL && dot(quat_a, quat_b) < 0.0)
        quat_b = -quat_b; // angles in [-pi, pi]
    float4 rel = qmul(qconj(quat_a), quat_b);
    float3 ra = qrot(sa.dq, s.fa_p);
    float3 rb = qrot(sb.dq, s.fb_p);

    if (j.kind == JOINT_PRISMATIC)
    {
        solve_prismatic(j, s, sa, sb, quat_a, rel, ra, rb, h, soft, use_bias, fixed_rotation);
        return;
    }
    if (j.kind == JOINT_WHEEL)
    {
        solve_wheel(j, s, sa, sb, quat_a, quat_b, rel, ra, rb, h, soft, use_bias, fixed_rotation);
        return;
    }
    if (j.kind == JOINT_DISTANCE)
    {
        float3 d = s.delta_center + (sb.dp - sa.dp) + rb - ra;
        float l = length(d);
        float3 u = l > 1e-6 ? d / l : s.axis;
        float3 rna = cross(ra, u);
        float3 rnb = cross(rb, u);
        float k = s.inv_mass_a + s.inv_mass_b + dot(rna, mul(i_a, rna)) + dot(rnb, mul(i_b, rnb));
        float mass_ = k > 0.0 ? 1.0 / k : 0.0;
        if ((j.flags & JF_SPRING) != 0u && j.hertz > 0.0 && j.min_length < j.max_length)
        {
            Soft sp = make_soft(j.hertz, j.damping, h);
            float cdot = dot(u, (sb.v + cross(sb.w, rb)) - (sa.v + cross(sa.w, ra)));
            float delta = -sp.mass_scale * mass_ * (cdot + sp.bias_rate * (l - j.rest_length)) - sp.impulse_scale * s.spring_impulse;
            s.spring_impulse += delta;
            apply_linear(s, ra, rb, delta * u, sa, sb);
        }
        {
            float cdot = dot(u, (sb.v + cross(sb.w, rb)) - (sa.v + cross(sa.w, ra)));
            float delta = limit_row(l - j.min_length, cdot, mass_, s.lower_impulse, use_bias, soft, inv_h);
            apply_linear(s, ra, rb, delta * u, sa, sb);
        }
        {
            float cdot = -dot(u, (sb.v + cross(sb.w, rb)) - (sa.v + cross(sa.w, ra)));
            float delta = limit_row(j.max_length - l, cdot, mass_, s.upper_impulse, use_bias, soft, inv_h);
            apply_linear(s, ra, rb, -delta * u, sa, sb);
        }
        if ((j.flags & JF_MOTOR) != 0u)
        {
            float cdot = dot(u, (sb.v + cross(sb.w, rb)) - (sa.v + cross(sa.w, ra)));
            float old = s.motor_impulse;
            float max_i = h * j.max_motor;
            s.motor_impulse = clamp(old + mass_ * (j.motor_speed - cdot), -max_i, max_i);
            apply_linear(s, ra, rb, (s.motor_impulse - old) * u, sa, sb);
        }
        return;
    }

    if (!fixed_rotation)
    {
        float3 cdot = sb.w - sa.w;
        float3 angular = float3(0.0);
        if (j.kind == JOINT_REVOLUTE && (j.flags & (JF_SPRING | JF_MOTOR | JF_LIMIT)) != 0u)
        {
            float3 axis = s.axis;
            float3 ga = mul(i_a, axis);
            float3 gb = mul(i_b, axis);
            float k = dot(axis, ga + gb);
            float axial_cdot = dot(cdot, axis);
            float axial = 0.0;
            if ((j.flags & JF_SPRING) != 0u)
            {
                Soft sp = make_soft(j.hertz, j.damping, h);
                float c = unwind(twist_angle(rel) - j.target);
                float delta = -sp.mass_scale * s.axial_mass * (axial_cdot + sp.bias_rate * c) - sp.impulse_scale * s.spring_impulse;
                s.spring_impulse += delta;
                axial_cdot += k * delta;
                axial += delta;
            }
            if ((j.flags & JF_MOTOR) != 0u)
            {
                float old = s.motor_impulse;
                float max_i = j.max_motor * h;
                float delta = clamp(-s.axial_mass * (axial_cdot - j.motor_speed), -max_i - old, max_i - old);
                s.motor_impulse = old + delta;
                axial_cdot += k * delta;
                axial += delta;
            }
            if ((j.flags & JF_LIMIT) != 0u)
            {
                float angle = twist_angle(rel);
                float dl = limit_row(angle - j.lower, axial_cdot, s.axial_mass, s.lower_impulse, use_bias, soft, inv_h);
                axial_cdot += k * dl;
                axial += dl;
                float du = limit_row(j.upper - angle, -axial_cdot, s.axial_mass, s.upper_impulse, use_bias, soft, inv_h);
                axial -= du;
            }
            sa.w -= axial * ga;
            sb.w += axial * gb;
            cdot = sb.w - sa.w;
        }
        if (j.kind == JOINT_REVOLUTE)
        {
            // collinearity of the axes as a 2x2 block
            float2 bias = float2(0.0);
            float mass_scale = 1.0;
            float impulse_scale = 0.0;
            if (use_bias)
            {
                bias = soft.bias_rate * rel.xy;
                mass_scale = soft.mass_scale;
                impulse_scale = soft.impulse_scale;
            }
            float3 px = 0.5 * qrot(quat_a, rel.w * float3(1.0, 0.0, 0.0) + cross(rel.xyz, float3(1.0, 0.0, 0.0)));
            float3 py = 0.5 * qrot(quat_a, rel.w * float3(0.0, 1.0, 0.0) + cross(rel.xyz, float3(0.0, 1.0, 0.0)));
            s.perp_x = px;
            s.perp_y = py;
            float kxx = dot(px, mul(isum, px));
            float kyy = dot(py, mul(isum, py));
            float kxy = dot(px, mul(isum, py));
            float det = kxx * kyy - kxy * kxy;
            float2 rhs = float2(dot(cdot, px), dot(cdot, py)) + bias;
            float2 sol = det != 0.0 ? float2(kyy * rhs.x - kxy * rhs.y, kxx * rhs.y - kxy * rhs.x) / det : float2(0.0);
            float2 delta = -mass_scale * sol - impulse_scale * s.perp_impulse;
            s.perp_impulse += delta;
            angular += delta.x * px + delta.y * py;
        }
        else if (j.kind == JOINT_SPHERICAL)
        {
            if ((j.flags & JF_TWIST) != 0u)
            {
                float twist = twist_angle(rel);
                float3 jac = s.twist_jac;
                float3 response = mul(isum, jac);
                float dl = limit_row(twist - j.lower, dot(cdot, jac), s.twist_mass, s.lower_impulse, use_bias, soft, inv_h);
                cdot += dl * response;
                angular += dl * jac;
                float du = limit_row(j.upper - twist, -dot(cdot, jac), s.twist_mass, s.upper_impulse, use_bias, soft, inv_h);
                cdot -= du * response;
                angular -= du * jac;
            }
            if ((j.flags & JF_CONE) != 0u)
            {
                // swing axis from the current frames (it turns while the body swings, and is
                // undefined when the axes are aligned at prepare time)
                float3 za = qrot(quat_a, float3(0.0, 0.0, 1.0));
                float3 zb = qrot(quat_b, float3(0.0, 0.0, 1.0));
                float3 c = cross(za, zb);
                float lc = length(c);
                if (lc > 1e-6)
                {
                    s.axis = c / lc;
                    float k = dot(s.axis, mul(isum, s.axis));
                    s.axial_mass = k > 0.0 ? 1.0 / k : 0.0;
                }
                float swing = swing_angle(rel);
                float d = limit_row(j.cone - swing, -dot(cdot, s.axis), s.axial_mass, s.swing_impulse, use_bias, soft, inv_h);
                angular -= d * s.axis;
            }
        }
        else if (j.kind == JOINT_WELD)
        {
            float3 bias = float3(0.0);
            float mass_scale = 1.0;
            float impulse_scale = 0.0;
            if (use_bias)
            {
                float3 c = -qrot(quat_a, delta_rotation(rel, float4(0.0, 0.0, 0.0, 1.0)));
                bias = soft.bias_rate * c;
                mass_scale = soft.mass_scale;
                impulse_scale = soft.impulse_scale;
            }
            float3 impulse = -mass_scale * mul(s.rot_mass, cdot + bias) - impulse_scale * s.angular_impulse;
            s.angular_impulse += impulse;
            angular += impulse;
        }
        sa.w -= mul(i_a, angular);
        sb.w += mul(i_b, angular);
    }

    // point-to-point (spherical, revolute, weld)
    {
        float3 cdot = (sb.v + cross(sb.w, rb)) - (sa.v + cross(sa.w, ra));
        float3 bias = float3(0.0);
        float mass_scale = 1.0;
        float impulse_scale = 0.0;
        if (use_bias)
        {
            float3 sep = (sb.dp - sa.dp) + (rb - ra) + s.delta_center;
            bias = soft.bias_rate * sep;
            mass_scale = soft.mass_scale;
            impulse_scale = soft.impulse_scale;
        }
        float3 bsol = solve_point(s.inv_mass_a, s.inv_mass_b, i_a, i_b, ra, rb, cdot + bias);
        float3 impulse = -mass_scale * bsol - impulse_scale * s.linear_impulse;
        s.linear_impulse += impulse;
        apply_linear(s, ra, rb, impulse, sa, sb);
    }
}

[Job("joint_solve")]
[Phase("substep")]
[Colored("JointPair.a,JointPair.b")]
[After("warm_start")]
void joint_solve([Field("JointPair.a")] uint64_t a, [Component("Joint")] Joint j, [Component("JointSolve")] inout JointSolve s,
                 RWLookup<Body> bodies, Frame frame)
{
    if (s.inactive != 0u)
        return;
    bool da, db;
    State sa = load_state(bodies, s.ref_a, da);
    State sb = load_state(bodies, s.ref_b, db);
    solve_joint(j, s, sa, sb, frame, true);
    if (da)
        store_state(bodies, s.ref_a, sa);
    if (db)
        store_state(bodies, s.ref_b, sb);
}

[Job("joint_relax")]
[Phase("substep")]
[Colored("JointPair.a,JointPair.b")]
[After("integrate_positions")]
void joint_relax([Field("JointPair.a")] uint64_t a, [Component("Joint")] Joint j, [Component("JointSolve")] inout JointSolve s,
                 RWLookup<Body> bodies, Frame frame)
{
    if (s.inactive != 0u)
        return;
    bool da, db;
    State sa = load_state(bodies, s.ref_a, da);
    State sb = load_state(bodies, s.ref_b, db);
    solve_joint(j, s, sa, sb, frame, false);
    if (da)
        store_state(bodies, s.ref_a, sa);
    if (db)
        store_state(bodies, s.ref_b, sb);
}

// joints keep their bodies in one island
[Job("propagate_joints")]
[Phase("islands")]
[Colored("JointPair.a,JointPair.b")]
[After("propagate")]
void propagate_joints([Field("JointPair.a")] uint64_t a, [Field("JointPair.b")] uint64_t b, RWLookup<Rest> rest)
{
    Rest ra, rb;
    if (!rest.get(a, ra) || !rest.get(b, rb) || ra.asleep != 0u || rb.asleep != 0u)
        return;
    float m = min(ra.island, rb.island);
    if (ra.island != m)
    {
        ra.island = m;
        rest.set(a, ra);
    }
    if (rb.island != m)
    {
        rb.island = m;
        rest.set(b, rb);
    }
}
