// Slang-Eng physics library (spec 08, P3b-P3e): shapes (convex hulls in P3e), collision, ray and
// shape casts and the character mover, shared by the physics
// jobs and by game jobs (`import physics_lib;`). Collision: our own SAT + clipping; the rest of
// the physics follows box3d (Erin Catto, MIT license).
module physics_lib;
import fabric;
import schema;

public static const float SLOP = 0.005;                    // linear slop (m)
public static const float SPECULATIVE = 4.0 * SLOP;        // speculative contact distance
public static const float AABB_MARGIN = 0.1;               // contacts live while bounds are this close
public static const uint SHAPE_SPHERE = 0u;
public static const uint SHAPE_BOX = 1u;
// capsule: a sphere of radius extent.x swept along the local y axis from -extent.y to +extent.y
public static const uint SHAPE_CAPSULE = 2u;

// ---- math --------------------------------------------------------------------------------------
public float3 qrot(float4 q, float3 v)
{
    float3 t = 2.0 * cross(q.xyz, v);
    return v + q.w * t + cross(q.xyz, t);
}
public float3 qinvrot(float4 q, float3 v) { return qrot(float4(-q.xyz, q.w), v); }
public float4 qmul(float4 a, float4 b) { return float4(a.w * b.xyz + b.w * a.xyz + cross(a.xyz, b.xyz), a.w * b.w - dot(a.xyz, b.xyz)); }

// box3d b3IntegrateRotation: q2 = normalize(q1 + 0.5 * (dr, 0) * q1)
public float4 integrate_rotation(float4 q1, float3 dr)
{
    float4 qd = qmul(float4(0.5 * dr, 0.0), q1);
    return normalize(float4(q1.xyz + qd.xyz, q1.w + qd.w));
}

// unit vector perpendicular to n (box3d b3Perp)
public float3 perp(float3 n)
{
    float3 t = abs(n.x) >= 0.57735 ? float3(n.y, -n.x, 0.0) : float3(0.0, n.z, -n.y);
    return normalize(t);
}

public float3x3 zero3() { return float3x3(float3(0.0), float3(0.0), float3(0.0)); }

// ---- bounds ---------------------------------------------------------------------------------------
// Half extents of a collider's world AABB.
public float3 aabb_half(uint shape, float3 e, float4 q)
{
    if (shape == SHAPE_SPHERE)
        return float3(e.x);
    if (shape == SHAPE_CAPSULE)
        return abs(qrot(q, float3(0.0, e.y, 0.0))) + float3(e.x);
    float3 a0 = qrot(q, float3(1.0, 0.0, 0.0));
    float3 a1 = qrot(q, float3(0.0, 1.0, 0.0));
    float3 a2 = qrot(q, float3(0.0, 0.0, 1.0));
    return abs(a0) * e.x + abs(a1) * e.y + abs(a2) * e.z;
}

public bool aabbs_touch(float3 pa, float3 ha, float3 pb, float3 hb)
{
    return all(abs(pb - pa) <= ha + hb + AABB_MARGIN);
}

// ---- collision ---------------------------------------------------------------------------------
// Up to 8 candidate points (midpoints between the surfaces) with separations; normal from a to b.
public struct Points
{
    public uint n;
    public float3 normal;
    public float3 p[8];
    public float s[8];
};

public void add_point(inout Points pts, float3 p, float s)
{
    if (pts.n < 8u && s <= SPECULATIVE)
    {
        pts.p[pts.n] = p;
        pts.s[pts.n] = s;
        pts.n += 1u;
    }
}

public Points collide_spheres(float3 ca, float ra, float3 cb, float rb)
{
    Points pts;
    pts.n = 0u;
    float3 d = cb - ca;
    float dist = length(d);
    pts.normal = dist > 1e-6 ? d / dist : float3(0.0, 1.0, 0.0);
    float s = dist - ra - rb;
    add_point(pts, ca + pts.normal * (ra + 0.5 * s), s);
    return pts;
}

// box a (center, rotation, half extents) against sphere b
public Points collide_box_sphere(float3 ca, float4 qa, float3 ha, float3 cb, float rb)
{
    Points pts;
    pts.n = 0u;
    float3 c = qinvrot(qa, cb - ca);
    float3 q = clamp(c, -ha, ha);
    float3 nl;
    float s;
    float3 surf;
    if (all(q == c))
    {
        // center inside: leave through the nearest face
        float3 depth = ha - abs(c);
        uint i = depth.x < depth.y ? (depth.x < depth.z ? 0u : 2u) : (depth.y < depth.z ? 1u : 2u);
        nl = float3(0.0);
        nl[i] = c[i] >= 0.0 ? 1.0 : -1.0;
        surf = c;
        surf[i] = nl[i] * ha[i];
        s = -depth[i] - rb;
    }
    else
    {
        float3 d = c - q;
        float dist = length(d);
        nl = d / dist;
        surf = q;
        s = dist - rb;
    }
    pts.normal = qrot(qa, nl);
    float3 pa = ca + qrot(qa, surf);
    add_point(pts, pa + pts.normal * (0.5 * s), s);
    return pts;
}

// separation of boxes a, b along unit axis l (centers t = cb - ca apart)
public float sat_axis(float3 l, float3 t, float3 a0, float3 a1, float3 a2, float3 ha, float3 b0, float3 b1, float3 b2, float3 hb)
{
    float ra = ha.x * abs(dot(a0, l)) + ha.y * abs(dot(a1, l)) + ha.z * abs(dot(a2, l));
    float rb = hb.x * abs(dot(b0, l)) + hb.y * abs(dot(b1, l)) + hb.z * abs(dot(b2, l));
    return abs(dot(t, l)) - ra - rb;
}

public float3 axis_of(float4 q, uint i)
{
    float3 e = float3(0.0);
    e[i] = 1.0;
    return qrot(q, e);
}

// Clips polygon `poly` (n points) against the half space dot(x, l) <= d; at most 8 points.
public void clip(inout float3 poly[8], inout uint n, float3 l, float d)
{
    float3 out_p[8];
    uint m = 0u;
    for (uint i = 0u; i < n; ++i)
    {
        float3 a = poly[i];
        float3 b = poly[(i + 1u) % n];
        float da = dot(a, l) - d;
        float db = dot(b, l) - d;
        if (da <= 0.0 && m < 8u)
        {
            out_p[m] = a;
            m += 1u;
        }
        if (da * db < 0.0 && m < 8u)
        {
            out_p[m] = a + (b - a) * (da / (da - db));
            m += 1u;
        }
    }
    for (uint i = 0u; i < m; ++i)
        poly[i] = out_p[i];
    n = m;
}

public Points collide_boxes(float3 ca, float4 qa, float3 ha, float3 cb, float4 qb, float3 hb)
{
    Points pts;
    pts.n = 0u;
    pts.normal = float3(0.0, 1.0, 0.0);
    float3 a[3] = { axis_of(qa, 0u), axis_of(qa, 1u), axis_of(qa, 2u) };
    float3 b[3] = { axis_of(qb, 0u), axis_of(qb, 1u), axis_of(qb, 2u) };
    float3 t = cb - ca;
    // face axes of a, then b
    float best_a = -1e30;
    uint ia = 0u;
    for (uint i = 0u; i < 3u; ++i)
    {
        float s = sat_axis(a[i], t, a[0], a[1], a[2], ha, b[0], b[1], b[2], hb);
        if (s > best_a)
        {
            best_a = s;
            ia = i;
        }
    }
    float best_b = -1e30;
    uint ib = 0u;
    for (uint i = 0u; i < 3u; ++i)
    {
        float s = sat_axis(b[i], t, a[0], a[1], a[2], ha, b[0], b[1], b[2], hb);
        if (s > best_b)
        {
            best_b = s;
            ib = i;
        }
    }
    float best_e = -1e30;
    uint ie = 0u;
    float3 le = float3(0.0);
    for (uint i = 0u; i < 3u; ++i)
    {
        for (uint j = 0u; j < 3u; ++j)
        {
            float3 c = cross(a[i], b[j]);
            float len = length(c);
            if (len < 1e-4)
                continue; // parallel edges: covered by the face axes
            c /= len;
            float s = sat_axis(c, t, a[0], a[1], a[2], ha, b[0], b[1], b[2], hb);
            if (s > best_e)
            {
                best_e = s;
                ie = i * 3u + j;
                le = c;
            }
        }
    }
    float best_face = max(best_a, best_b);
    if (max(best_face, best_e) > SPECULATIVE)
        return pts; // separated

    // edge contact only if clearly better than any face (prefer faces: stable manifolds)
    if (best_e > best_face + 0.5 * SLOP)
    {
        uint i = ie / 3u;
        uint j = ie % 3u;
        float3 n = dot(le, t) < 0.0 ? -le : le; // from a to b
        // supporting edges: centers moved to the corners toward the other box
        float3 pa = ca;
        float3 pb = cb;
        for (uint k = 0u; k < 3u; ++k)
        {
            if (k != i)
                pa += a[k] * (ha[k] * (dot(a[k], n) >= 0.0 ? 1.0 : -1.0));
            if (k != j)
                pb += b[k] * (hb[k] * (dot(b[k], n) >= 0.0 ? -1.0 : 1.0));
        }
        // closest points of the segments pa + u a[i] (|u| <= ha[i]) and pb + v b[j]
        float3 da = a[i];
        float3 db = b[j];
        float3 r = pa - pb;
        float e = dot(da, db);
        float f1 = dot(da, r);
        float f2 = dot(db, r);
        float den = 1.0 - e * e;
        float u = den > 1e-6 ? clamp((e * f2 - f1) / den, -ha[i], ha[i]) : 0.0;
        float v = clamp(e * u + f2, -hb[j], hb[j]);
        u = clamp(e * v - f1, -ha[i], ha[i]);
        float3 qa_ = pa + da * u;
        float3 qb_ = pb + db * v;
        float s = dot(qb_ - qa_, n);
        pts.normal = n;
        add_point(pts, 0.5 * (qa_ + qb_), s);
        return pts;
    }

    // face contact: reference face on a (or b if clearly better), incident face on the other
    bool ref_a = best_b <= best_a + 0.1 * SLOP;
    float3 cr = ref_a ? ca : cb;
    float3 ci = ref_a ? cb : ca;
    float3 hr = ref_a ? ha : hb;
    float3 hi = ref_a ? hb : ha;
    float3 r_ax[3] = { ref_a ? a[0] : b[0], ref_a ? a[1] : b[1], ref_a ? a[2] : b[2] };
    float3 i_ax[3] = { ref_a ? b[0] : a[0], ref_a ? b[1] : a[1], ref_a ? b[2] : a[2] };
    uint k = ref_a ? ia : ib;
    float3 nref = r_ax[k];
    if (dot(nref, ci - cr) < 0.0)
        nref = -nref; // points from the reference box to the incident box
    // incident face: most anti-parallel to nref
    uint fi = 0u;
    float fd = 0.0;
    for (uint j = 0u; j < 3u; ++j)
    {
        float d = dot(i_ax[j], nref);
        if (abs(d) > abs(fd))
        {
            fd = d;
            fi = j;
        }
    }
    float3 ni = fd > 0.0 ? -i_ax[fi] : i_ax[fi];
    uint u1 = (fi + 1u) % 3u;
    uint u2 = (fi + 2u) % 3u;
    float3 fc = ci + ni * hi[fi];
    float3 e1 = i_ax[u1] * hi[u1];
    float3 e2 = i_ax[u2] * hi[u2];
    float3 poly[8];
    poly[0] = fc + e1 + e2;
    poly[1] = fc - e1 + e2;
    poly[2] = fc - e1 - e2;
    poly[3] = fc + e1 - e2;
    uint n = 4u;
    // side planes of the reference face
    uint s1 = (k + 1u) % 3u;
    uint s2 = (k + 2u) % 3u;
    clip(poly, n, r_ax[s1], dot(cr, r_ax[s1]) + hr[s1]);
    clip(poly, n, -r_ax[s1], -dot(cr, r_ax[s1]) + hr[s1]);
    clip(poly, n, r_ax[s2], dot(cr, r_ax[s2]) + hr[s2]);
    clip(poly, n, -r_ax[s2], -dot(cr, r_ax[s2]) + hr[s2]);
    float3 rc = cr + nref * hr[k]; // reference face center
    pts.normal = ref_a ? nref : -nref;
    for (uint j = 0u; j < n; ++j)
    {
        float s = dot(poly[j] - rc, nref);
        add_point(pts, poly[j] - nref * (0.5 * s), s);
    }
    return pts;
}

// At most 4 points: the deepest, the farthest from it, then the largest triangles on both sides.
public void reduce(inout Points pts)
{
    if (pts.n <= 4u)
        return;
    uint i0 = 0u;
    for (uint i = 1u; i < pts.n; ++i)
        if (pts.s[i] < pts.s[i0])
            i0 = i;
    uint i1 = i0;
    float best = -1.0;
    for (uint i = 0u; i < pts.n; ++i)
    {
        float3 d = pts.p[i] - pts.p[i0];
        if (dot(d, d) > best)
        {
            best = dot(d, d);
            i1 = i;
        }
    }
    uint i2 = i0;
    uint i3 = i0;
    float amax = 0.0;
    float amin = 0.0;
    for (uint i = 0u; i < pts.n; ++i)
    {
        float area = dot(cross(pts.p[i1] - pts.p[i0], pts.p[i] - pts.p[i0]), pts.normal);
        if (area > amax)
        {
            amax = area;
            i2 = i;
        }
        if (area < amin)
        {
            amin = area;
            i3 = i;
        }
    }
    uint keep[4] = { i0, i1, i2, i3 };
    Points r;
    r.n = 0u;
    r.normal = pts.normal;
    for (uint j = 0u; j < 4u; ++j)
    {
        bool dup = false;
        for (uint q = 0u; q < j; ++q)
            dup = dup || keep[q] == keep[j];
        if (!dup)
        {
            r.p[r.n] = pts.p[keep[j]];
            r.s[r.n] = pts.s[keep[j]];
            r.n += 1u;
        }
    }
    pts = r;
}

// ---- capsules (P3b) ---------------------------------------------------------------------------
public void capsule_segment(float3 c, float4 q, float h, out float3 p0, out float3 p1)
{
    float3 ax = qrot(q, float3(0.0, h, 0.0));
    p0 = c - ax;
    p1 = c + ax;
}

public float segment_param(float3 p0, float3 p1, float3 x)
{
    float3 d = p1 - p0;
    return clamp(dot(x - p0, d) / max(dot(d, d), 1e-12), 0.0, 1.0);
}

Points collide_capsule_sphere(float3 ca, float4 qa, float3 ea, float3 cb, float rb)
{
    float3 p0, p1;
    capsule_segment(ca, qa, ea.y, p0, p1);
    float3 x = lerp(p0, p1, segment_param(p0, p1, cb));
    return collide_spheres(x, ea.x, cb, rb);
}

Points collide_capsules(float3 ca, float4 qa, float3 ea, float3 cb, float4 qb, float3 eb)
{
    float3 a0, a1, b0, b1;
    capsule_segment(ca, qa, ea.y, a0, a1);
    capsule_segment(cb, qb, eb.y, b0, b1);
    float3 da = a1 - a0;
    float3 db = b1 - b0;
    float la = dot(da, da);
    float lb = dot(db, db);
    float3 c = cross(da, db);
    Points pts;
    pts.n = 0u;
    if (dot(c, c) < 1e-6 * max(la * lb, 1e-12) && la > 1e-12)
    {
        // parallel: up to two points over the overlap of b's projection onto a
        float u0 = clamp(dot(b0 - a0, da) / la, 0.0, 1.0);
        float u1 = clamp(dot(b1 - a0, da) / la, 0.0, 1.0);
        float lo = min(u0, u1);
        float hi = max(u0, u1);
        float us[2] = { lo, hi };
        uint count = hi - lo > 1e-4 ? 2u : 1u;
        for (uint k = 0u; k < count; ++k)
        {
            float3 x = a0 + us[k] * da;
            float3 y = lerp(b0, b1, segment_param(b0, b1, x));
            Points one = collide_spheres(x, ea.x, y, eb.x);
            pts.normal = one.normal;
            if (one.n > 0u)
                add_point(pts, one.p[0], one.s[0]);
        }
        return pts;
    }
    // closest points of the segments
    float3 r = a0 - b0;
    float e = dot(da, db);
    float f1 = dot(da, r);
    float f2 = dot(db, r);
    float den = la * lb - e * e;
    float s_ = den > 1e-12 ? clamp((e * f2 - f1 * lb) / den, 0.0, 1.0) : 0.0;
    float t_ = clamp((e * s_ + f2) / max(lb, 1e-12), 0.0, 1.0);
    s_ = clamp((e * t_ - f1) / max(la, 1e-12), 0.0, 1.0);
    return collide_spheres(a0 + s_ * da, ea.x, b0 + t_ * db, eb.x);
}

// box a against capsule b: the segment clipped against the box face it rests on (two points:
// capsules lying on faces are stable), otherwise the closest point as a sphere
Points collide_box_capsule(float3 ca, float4 qa, float3 ha, float3 cb, float4 qb, float3 eb)
{
    float r = eb.x;
    float3 p0, p1;
    capsule_segment(cb, qb, eb.y, p0, p1);
    float3 s0 = qinvrot(qa, p0 - ca);
    float3 s1 = qinvrot(qa, p1 - ca);
    // the face whose plane the segment is least below
    float best = -1e30;
    uint fi = 0u;
    float sign = 1.0;
    for (uint i = 0u; i < 3u; ++i)
    {
        for (uint k = 0u; k < 2u; ++k)
        {
            float sg = k == 0u ? 1.0 : -1.0;
            float sep = min(sg * s0[i], sg * s1[i]) - ha[i] - r;
            if (sep > best)
            {
                best = sep;
                fi = i;
                sign = sg;
            }
        }
    }
    Points pts;
    pts.n = 0u;
    if (best > SPECULATIVE)
    {
        pts.normal = float3(0.0, 1.0, 0.0);
        return pts;
    }
    // clip the segment to the face's side slab
    float3 d = s1 - s0;
    float t0 = 0.0;
    float t1 = 1.0;
    for (uint j = 0u; j < 3u; ++j)
    {
        if (j == fi)
            continue;
        if (abs(d[j]) < 1e-9)
        {
            if (abs(s0[j]) > ha[j])
                t1 = -1.0;
            continue;
        }
        float ta = (-ha[j] - s0[j]) / d[j];
        float tb = (ha[j] - s0[j]) / d[j];
        t0 = max(t0, min(ta, tb));
        t1 = min(t1, max(ta, tb));
    }
    float3 nl = float3(0.0);
    nl[fi] = sign;
    bool flat = abs(dot(normalize(d + float3(1e-9)), nl)) < 0.2; // the capsule lies along the face
    if (t0 <= t1 && flat)
    {
        pts.normal = qrot(qa, nl);
        float ts[2] = { t0, t1 };
        uint count = t1 - t0 > 1e-4 ? 2u : 1u;
        for (uint k = 0u; k < count; ++k)
        {
            float3 x = s0 + ts[k] * d;
            float sep = sign * x[fi] - ha[fi] - r;
            add_point(pts, ca + qrot(qa, x - nl * (r + 0.5 * sep)), sep);
        }
        return pts;
    }
    // otherwise: the segment point closest to the box (distance to a box is convex along a segment)
    float lo = 0.0;
    float hi = 1.0;
    for (uint it = 0u; it < 24u; ++it)
    {
        float m1 = lo + (hi - lo) / 3.0;
        float m2 = hi - (hi - lo) / 3.0;
        float3 x1 = s0 + m1 * d;
        float3 x2 = s0 + m2 * d;
        float d1 = length(x1 - clamp(x1, -ha, ha)) - (all(abs(x1) <= ha) ? min(min(ha.x - abs(x1.x), ha.y - abs(x1.y)), ha.z - abs(x1.z)) : 0.0);
        float d2 = length(x2 - clamp(x2, -ha, ha)) - (all(abs(x2) <= ha) ? min(min(ha.x - abs(x2.x), ha.y - abs(x2.y)), ha.z - abs(x2.z)) : 0.0);
        if (d1 < d2)
            hi = m2;
        else
            lo = m1;
    }
    float3 x = s0 + 0.5 * (lo + hi) * d;
    return collide_box_sphere(ca, qa, ha, ca + qrot(qa, x), r);
}

Points flip(Points p)
{
    p.normal = -p.normal;
    return p;
}

// ---- convex hulls (P3e) ---------------------------------------------------------------------------
// Pairs with a hull collide as point sets with a radius ("proxies": sphere 1 point, capsule 2, box 8,
// hull up to 32): GJK for the distance between the point sets, a separating shift when they overlap
// (below), then contact points by clipping the two support faces (the points of each proxy near its
// support plane).
public static const uint SHAPE_HULL = 3u;
public static const uint HULL_MAX = 64u;

// A convex hull as collision code reads it: its points in the body frame and the radius of the
// largest sphere at the center inside it (Hulls.get fills it from the shared point blob).
public struct HullShape
{
    public uint count;
    public float inner;
    public float3 p[HULL_MAX];
};

// Hull access for jobs (P3e, A0): the `Hull` component holds the point count, the inner radius and
// the id of the hull's `HullPoint` asset blob, which every body with that shape shares. Jobs take
// `Lookup<Hull>` and `Asset<HullPoint>` and pass `Hulls(lookup, points)` to the library.
public struct Hulls
{
    public Lookup<Hull> refs;
    public Asset<HullPoint> points;

    public __init(Lookup<Hull> hull_refs, Asset<HullPoint> hull_points)
    {
        refs = hull_refs;
        points = hull_points;
    }

    public uint64_t handle_of(uint id) { return refs.handle_of(id); }

    // The hull of the handle's instance; false (count 0) if it has none.
    public bool get(uint64_t h, out HullShape s)
    {
        s.count = 0u;
        s.inner = 0.0;
        Hull c;
        if (!refs.get(h, c))
            return false;
        s.count = min(min(c.count, points.count(c.points)), HULL_MAX);
        s.inner = c.inner;
        for (uint i = 0u; i < s.count; ++i)
            s.p[i] = points.get(c.points, i).p;
        return true;
    }
};

public struct Proxy
{
    public float3 p[HULL_MAX];
    public uint n;
    public float r;
    public float3 axis[3]; // the body's axes (candidate normals for overlaps)
};

// A collider as a world-space proxy (`h` is read for hulls only).
public Proxy make_proxy(float3 pos, float4 rot, uint shape, float3 e, HullShape h)
{
    Proxy x;
    x.n = 0u;
    x.r = 0.0;
    x.axis[0] = qrot(rot, float3(1.0, 0.0, 0.0));
    x.axis[1] = qrot(rot, float3(0.0, 1.0, 0.0));
    x.axis[2] = qrot(rot, float3(0.0, 0.0, 1.0));
    if (shape == SHAPE_SPHERE)
    {
        x.p[0] = pos;
        x.n = 1u;
        x.r = e.x;
    }
    else if (shape == SHAPE_CAPSULE)
    {
        capsule_segment(pos, rot, e.y, x.p[0], x.p[1]);
        x.n = 2u;
        x.r = e.x;
    }
    else if (shape == SHAPE_BOX)
    {
        for (uint i = 0u; i < 8u; ++i)
        {
            float3 c = float3((i & 1u) != 0u ? e.x : -e.x, (i & 2u) != 0u ? e.y : -e.y, (i & 4u) != 0u ? e.z : -e.z);
            x.p[i] = pos + qrot(rot, c);
        }
        x.n = 8u;
    }
    else
    {
        x.n = min(h.count, HULL_MAX);
        for (uint i = 0u; i < x.n; ++i)
            x.p[i] = pos + qrot(rot, h.p[i]);
    }
    return x;
}

// A box as a proxy, clipped (in its frame) to the part within `reach` of `c`: far corners of a large
// box (a ground slab) would drown the small distances near the contact in float rounding, and only
// the part near the other shape can touch it.
public Proxy box_proxy_near(float3 pos, float4 rot, float3 e, float3 c, float reach)
{
    float3 l = qinvrot(rot, c - pos);
    float3 lo = max(-e, l - float3(reach));
    float3 hi = min(e, l + float3(reach));
    hi = max(hi, lo); // apart: a flat sliver, far away
    HullShape none;
    none.count = 0u;
    return make_proxy(pos + qrot(rot, 0.5 * (lo + hi)), rot, SHAPE_BOX, 0.5 * (hi - lo), none);
}

public float3 support(Proxy x, float3 d)
{
    float3 best = x.p[0];
    float bd = dot(best, d);
    for (uint i = 1u; i < x.n; ++i)
    {
        float v = dot(x.p[i], d);
        if (v > bd)
        {
            bd = v;
            best = x.p[i];
        }
    }
    return best;
}

// GJK simplex: Minkowski points w = a - b with their sources
public struct Simplex
{
    public float3 w[4];
    public float3 a[4];
    public float3 b[4];
    public uint n;
};

// Closest point to the origin of the affine hull of q[0..m), barycentric weights in l. Triangles by
// their normal and area ratios, tetrahedra by signed volumes (better conditioned in float than the
// Gram matrix); false for degenerate sets.
bool affine_closest(float3 q[4], uint m, out float4 l, out float3 x)
{
    l = float4(0.0);
    x = q[0];
    if (m == 1u)
    {
        l.x = 1.0;
        return true;
    }
    float3 e1 = q[1] - q[0];
    if (m == 2u)
    {
        float ee = dot(e1, e1);
        if (ee < 1e-12)
            return false;
        float t = -dot(q[0], e1) / ee;
        l = float4(1.0 - t, t, 0.0, 0.0);
    }
    else if (m == 3u)
    {
        float3 e2 = q[2] - q[0];
        float3 n = cross(e1, e2);
        float nn = dot(n, n);
        if (nn < 1e-10 * dot(e1, e1) * dot(e2, e2) || nn < 1e-20)
            return false;
        float3 p = n * (dot(q[0], n) / nn); // the origin projected onto the plane
        float a0 = dot(cross(q[1] - p, q[2] - p), n) / nn;
        float a1 = dot(cross(q[2] - p, q[0] - p), n) / nn;
        l = float4(a0, a1, 1.0 - a0 - a1, 0.0);
    }
    else
    {
        float3 e2 = q[2] - q[0];
        float3 e3 = q[3] - q[0];
        float v = dot(e1, cross(e2, e3));
        if (abs(v) < 1e-6 * length(e1) * length(e2) * length(e3) || abs(v) < 1e-20)
            return false;
        float v0 = dot(q[1], cross(q[2], q[3]));
        float v1 = dot(-q[0], cross(e2, e3));
        float v2 = dot(e1, cross(-q[0], e3));
        l = float4(v0, v1, v2, 0.0) / v;
        l.w = 1.0 - l.x - l.y - l.z;
    }
    x = l.x * q[0] + l.y * q[1] + l.z * q[2] + l.w * q[3];
    return true;
}

// Reduces the simplex to the face nearest the origin (every subset is tried: at most 15) and
// returns that closest point.
float3 simplex_closest(inout Simplex s, out float4 weights)
{
    float best = 1e30;
    uint best_mask = 1u;
    float4 best_l = float4(1.0, 0.0, 0.0, 0.0);
    float3 best_x = s.w[0];
    uint full = (1u << s.n) - 1u;
    for (uint mask = 1u; mask <= full; ++mask)
    {
        float3 q[4];
        uint m = 0u;
        for (uint i = 0u; i < s.n; ++i)
        {
            if ((mask & (1u << i)) != 0u)
            {
                q[m] = s.w[i];
                m += 1u;
            }
        }
        for (uint i = m; i < 4u; ++i)
            q[i] = float3(0.0);
        float4 l;
        float3 x;
        if (!affine_closest(q, m, l, x))
            continue;
        if (l.x < -1e-6 || l.y < -1e-6 || l.z < -1e-6 || l.w < -1e-6)
            continue;
        float d = dot(x, x);
        if (d < best)
        {
            best = d;
            best_mask = mask;
            best_l = l;
            best_x = x;
        }
    }
    Simplex r;
    r.n = 0u;
    for (uint i = 0u; i < s.n; ++i)
    {
        if ((best_mask & (1u << i)) != 0u)
        {
            r.w[r.n] = s.w[i];
            r.a[r.n] = s.a[i];
            r.b[r.n] = s.b[i];
            r.n += 1u;
        }
    }
    s = r; // the weights follow the reduced simplex's order (subsets keep the index order)
    weights = best_l;
    return best_x;
}

public struct Distance
{
    public float dist;   // between the point sets (0 when they overlap)
    public float3 pa;    // closest points
    public float3 pb;
    public bool overlap;
};

// GJK distance between two point sets (radii not included).
public Distance gjk(Proxy A, Proxy B)
{
    Simplex s;
    s.n = 1u;
    s.a[0] = A.p[0];
    s.b[0] = B.p[0];
    s.w[0] = s.a[0] - s.b[0];
    float3 v = s.w[0];
    float4 l = float4(1.0, 0.0, 0.0, 0.0);
    Distance r;
    r.overlap = false;
    for (uint it = 0u; it < 40u; ++it)
    {
        float vv = dot(v, v);
        if (vv < 1e-12)
        {
            r.overlap = true;
            break;
        }
        float3 sa = support(A, -v);
        float3 sb = support(B, v);
        float3 w = sa - sb;
        if (vv - dot(v, w) <= 1e-5 * vv)
            break; // no more progress
        bool dup = false;
        for (uint i = 0u; i < s.n; ++i)
        {
            float3 dw = s.w[i] - w;
            dup = dup || dot(dw, dw) <= 1e-10 * (1.0 + dot(w, w));
        }
        if (dup)
            break;
        s.a[s.n] = sa;
        s.b[s.n] = sb;
        s.w[s.n] = w;
        s.n += 1u;
        v = simplex_closest(s, l);
        if (s.n == 4u)
        {
            r.overlap = true; // the origin is inside the tetrahedron
            break;
        }
    }
    float3 pa = float3(0.0);
    float3 pb = float3(0.0);
    for (uint i = 0u; i < s.n; ++i)
    {
        pa += l[i] * s.a[i];
        pb += l[i] * s.b[i];
    }
    r.pa = pa;
    r.pb = pb;
    r.dist = r.overlap ? 0.0 : length(v);
    return r;
}

// The proxy's points within `tol` of its support plane along d, in counter-clockwise order around d
// (at most 8: larger faces are subsampled); `top` is the plane's offset.
uint support_face(Proxy x, float3 d, float tol, out float3 face[8], out float top)
{
    top = -1e30;
    for (uint i = 0u; i < x.n; ++i)
        top = max(top, dot(x.p[i], d));
    float3 pts[32];
    uint m = 0u;
    for (uint i = 0u; i < x.n; ++i)
    {
        if (dot(x.p[i], d) >= top - tol)
        {
            pts[m] = x.p[i];
            m += 1u;
        }
    }
    for (uint i = 0u; i < 8u; ++i)
        face[i] = pts[0];
    if (m <= 2u)
    {
        for (uint i = 0u; i < m; ++i)
            face[i] = pts[i];
        return m;
    }
    float3 c = float3(0.0);
    for (uint i = 0u; i < m; ++i)
        c += pts[i];
    c /= float(m);
    float3 u = perp(d);
    float3 v = cross(d, u);
    float ang[32];
    for (uint i = 0u; i < m; ++i)
        ang[i] = atan2(dot(pts[i] - c, v), dot(pts[i] - c, u));
    for (uint i = 1u; i < m; ++i) // insertion sort by angle
    {
        float ka = ang[i];
        float3 kp = pts[i];
        int j = int(i) - 1;
        while (j >= 0 && ang[j] > ka)
        {
            ang[j + 1] = ang[j];
            pts[j + 1] = pts[j];
            j -= 1;
        }
        ang[j + 1] = ka;
        pts[j + 1] = kp;
    }
    uint k = min(m, 8u);
    for (uint i = 0u; i < k; ++i)
        face[i] = pts[(i * m) / k];
    return k;
}

// keeps the part of segment p0..p1 with dot(x, l) <= d; false when nothing is left
bool clip_segment(inout float3 p0, inout float3 p1, float3 l, float d)
{
    float d0 = dot(p0, l) - d;
    float d1 = dot(p1, l) - d;
    if (d0 > 0.0 && d1 > 0.0)
        return false;
    if (d0 > 0.0)
        p0 = p0 + (p1 - p0) * (d0 / (d0 - d1));
    else if (d1 > 0.0)
        p1 = p0 + (p1 - p0) * (d0 / (d0 - d1));
    return true;
}

// Contact points of two proxies. n: normal from A to B; core: distance of the point sets (negative:
// penetration); pa, pb: witness points.
Points proxy_manifold(Proxy A, Proxy B, float3 n, float core, float3 pa, float3 pb)
{
    Points pts;
    pts.n = 0u;
    pts.normal = n;
    float tol = 2.0 * SPECULATIVE;
    float3 fa[8];
    float3 fb[8];
    float top_a, top_b;
    uint ma = support_face(A, n, tol, fa, top_a);
    uint mb = support_face(B, -n, tol, fb, top_b);
    float low_b = -top_b; // B's support plane along n
    bool ref_a = ma >= 3u && ma >= mb;
    bool ref_b = !ref_a && mb >= 3u;
    if (ref_a || ref_b)
    {
        // clip the incident points against the reference polygon's side planes
        float3 refp[8];
        uint mr = ref_a ? ma : mb;
        float3 rn = ref_a ? n : -n;
        float3 inc[8];
        uint mi = ref_a ? mb : ma;
        for (uint i = 0u; i < 8u; ++i)
        {
            refp[i] = ref_a ? fa[i] : fb[i];
            inc[i] = ref_a ? fb[i] : fa[i];
        }
        bool any = true;
        for (uint i = 0u; i < mr && any; ++i)
        {
            float3 e = refp[(i + 1u) % mr] - refp[i];
            float3 l = cross(e, rn);
            float ll = length(l);
            if (ll < 1e-9)
                continue;
            l /= ll;
            float d = dot(refp[i], l) + 1e-5;
            if (mi >= 3u)
            {
                clip(inc, mi, l, d);
                any = mi > 0u;
            }
            else if (mi == 2u)
                any = clip_segment(inc[0], inc[1], l, d);
            else
                any = dot(inc[0], l) <= d;
        }
        if (any)
        {
            for (uint i = 0u; i < mi; ++i)
            {
                float3 x = inc[i];
                if (ref_a)
                {
                    float s = dot(x, n) - top_a - A.r - B.r;
                    add_point(pts, x - n * (B.r + 0.5 * s), s);
                }
                else
                {
                    float s = low_b - dot(x, n) - A.r - B.r;
                    add_point(pts, x + n * (A.r + 0.5 * s), s);
                }
            }
        }
    }
    if (pts.n == 0u)
    {
        float s = core - A.r - B.r;
        add_point(pts, 0.5 * (pa + n * A.r + pb - n * B.r), s);
    }
    return pts;
}

// overlap of the point sets along unit c (from A to B): positive when they overlap along it
float overlap_along(Proxy A, Proxy B, float3 c)
{
    float hi_a = -1e30;
    float lo_b = 1e30;
    for (uint i = 0u; i < A.n; ++i)
        hi_a = max(hi_a, dot(A.p[i], c));
    for (uint i = 0u; i < B.n; ++i)
        lo_b = min(lo_b, dot(B.p[i], c));
    return hi_a - lo_b;
}

// Collision of two proxies (any shapes): GJK, a separating shift on overlap, support-face clipping.
// Overlaps are the resting state (contacts settle slightly inside each other). Their normal: the
// least overlapping of a few candidate axes (both bodies' axes, the center direction) separates
// the sets once B is moved along it just past the overlap; GJK on that pair then finds the touching
// features, whose normal is the contact normal (EPA from a nearly flat GJK simplex was unreliable
// for these shallow overlaps).
public Points collide_proxies(Proxy A0, Proxy B0)
{
    // near the origin: world coordinates far out would cost float precision
    float3 origin = A0.p[0];
    Proxy A = A0;
    Proxy B = B0;
    for (uint i = 0u; i < A.n; ++i)
        A.p[i] -= origin;
    for (uint i = 0u; i < B.n; ++i)
        B.p[i] -= origin;
    Distance g = gjk(A, B);
    float3 n;
    float core;
    float3 pa = g.pa;
    float3 pb = g.pb;
    if (!g.overlap && g.dist > 1e-3)
    {
        n = (g.pb - g.pa) / g.dist;
        core = g.dist;
    }
    else // overlapping or nearly touching (the closest points' difference would be mostly rounding)
    {
        float3 ca = float3(0.0);
        float3 cb = float3(0.0);
        for (uint i = 0u; i < A.n; ++i)
            ca += A.p[i];
        for (uint i = 0u; i < B.n; ++i)
            cb += B.p[i];
        float3 cd = cb / float(B.n) - ca / float(A.n);
        float3 cands[7] = { A.axis[0], A.axis[1], A.axis[2], B.axis[0], B.axis[1], B.axis[2],
                            length(cd) > 1e-9 ? normalize(cd) : float3(0.0, 1.0, 0.0) };
        float3 n0 = cands[6];
        float best = 1e30;
        for (uint k = 0u; k < 14u; ++k)
        {
            float3 c = (k & 1u) == 0u ? cands[k >> 1u] : -cands[k >> 1u];
            float ov = overlap_along(A, B, c);
            if (ov < best)
            {
                best = ov;
                n0 = c;
            }
        }
        float shift = max(best, 0.0) + 0.01;
        Proxy Bs = B;
        for (uint i = 0u; i < B.n; ++i)
            Bs.p[i] += n0 * shift;
        Distance h = gjk(A, Bs);
        n = (!h.overlap && h.dist > 1e-6) ? (h.pb - h.pa) / h.dist : n0;
        core = -overlap_along(A, B, n);
        pa = h.pa;
        pb = h.pb - n0 * shift;
    }
    if (core - A.r - B.r > SPECULATIVE)
    {
        Points none;
        none.n = 0u;
        none.normal = n;
        return none;
    }
    Points pts = proxy_manifold(A, B, n, core, pa, pb);
    for (uint i = 0u; i < pts.n; ++i)
        pts.p[i] += origin;
    reduce(pts);
    return pts;
}

// Contact points of two colliders (`ha`, `hb` are read for hulls only).
public Points collide(Transform ta, Collider ca, HullShape ha, Transform tb, Collider cb, HullShape hb)
{
    Points pts;
    uint sa = ca.shape;
    uint sb = cb.shape;
    if (sa == SHAPE_HULL || sb == SHAPE_HULL)
    {
        Proxy A = sa == SHAPE_BOX ? box_proxy_near(ta.pos, ta.rot, ca.extent, tb.pos, cb.radius + AABB_MARGIN)
                                  : make_proxy(ta.pos, ta.rot, sa, ca.extent, ha);
        Proxy B = sb == SHAPE_BOX ? box_proxy_near(tb.pos, tb.rot, cb.extent, ta.pos, ca.radius + AABB_MARGIN)
                                  : make_proxy(tb.pos, tb.rot, sb, cb.extent, hb);
        return collide_proxies(A, B);
    }
    if (sa == SHAPE_SPHERE && sb == SHAPE_SPHERE)
        pts = collide_spheres(ta.pos, ca.extent.x, tb.pos, cb.extent.x);
    else if (sa == SHAPE_BOX && sb == SHAPE_SPHERE)
        pts = collide_box_sphere(ta.pos, ta.rot, ca.extent, tb.pos, cb.extent.x);
    else if (sa == SHAPE_SPHERE && sb == SHAPE_BOX)
        pts = flip(collide_box_sphere(tb.pos, tb.rot, cb.extent, ta.pos, ca.extent.x));
    else if (sa == SHAPE_BOX && sb == SHAPE_BOX)
        pts = collide_boxes(ta.pos, ta.rot, ca.extent, tb.pos, tb.rot, cb.extent);
    else if (sa == SHAPE_CAPSULE && sb == SHAPE_SPHERE)
        pts = collide_capsule_sphere(ta.pos, ta.rot, ca.extent, tb.pos, cb.extent.x);
    else if (sa == SHAPE_SPHERE && sb == SHAPE_CAPSULE)
        pts = flip(collide_capsule_sphere(tb.pos, tb.rot, cb.extent, ta.pos, ca.extent.x));
    else if (sa == SHAPE_CAPSULE && sb == SHAPE_CAPSULE)
        pts = collide_capsules(ta.pos, ta.rot, ca.extent, tb.pos, tb.rot, cb.extent);
    else if (sa == SHAPE_BOX && sb == SHAPE_CAPSULE)
        pts = collide_box_capsule(ta.pos, ta.rot, ca.extent, tb.pos, tb.rot, cb.extent);
    else
        pts = flip(collide_box_capsule(tb.pos, tb.rot, cb.extent, ta.pos, ta.rot, ca.extent));
    reduce(pts);
    return pts;
}

public float3 get3(float v[12], uint i) { return float3(v[3u * i], v[3u * i + 1u], v[3u * i + 2u]); }
public void set3(inout float v[12], uint i, float3 x)
{
    v[3u * i] = x.x;
    v[3u * i + 1u] = x.y;
    v[3u * i + 2u] = x.z;
}

// ---- ray casts (P3b) ---------------------------------------------------------------------------
public struct RayHit
{
    public bool hit;
    public float t;      // distance along the (unit) direction
    public float3 normal;
    public uint id;      // instance id of the collider hit
};

bool ray_sphere(float3 o, float3 d, float3 c, float r, out float t)
{
    float3 m = o - c;
    float b = dot(m, d);
    float cc = dot(m, m) - r * r;
    t = 0.0;
    if (cc > 0.0 && b > 0.0)
        return false;
    float disc = b * b - cc;
    if (disc < 0.0 || cc <= 0.0)
        return false; // miss, or starting inside
    t = -b - sqrt(disc);
    return t >= 0.0;
}

// Ray (unit direction d) against a collider; t and the surface normal of the first entry. Rays that
// start inside a collider do not hit it.
public bool ray_collider(float3 o, float3 d, float3 pos, float4 rot, uint shape, float3 e, out float t, out float3 n)
{
    float3 lo = qinvrot(rot, o - pos);
    float3 ld = qinvrot(rot, d);
    t = 1e30;
    float3 nl = float3(0.0, 1.0, 0.0);
    bool hit = false;
    if (shape == SHAPE_SPHERE)
    {
        float ts;
        if (ray_sphere(lo, ld, float3(0.0), e.x, ts))
        {
            hit = true;
            t = ts;
            nl = normalize(lo + ts * ld);
        }
    }
    else if (shape == SHAPE_BOX)
    {
        float tmin = 0.0;
        float tmax = 1e30;
        uint axis = 3u;
        float sg = 1.0;
        bool ok = true;
        for (uint i = 0u; i < 3u; ++i)
        {
            if (abs(ld[i]) < 1e-12)
            {
                ok = ok && abs(lo[i]) <= e[i];
                continue;
            }
            float inv = 1.0 / ld[i];
            float t1 = (-e[i] - lo[i]) * inv;
            float t2 = (e[i] - lo[i]) * inv;
            float s_ = -1.0;
            if (t1 > t2)
            {
                float x = t1;
                t1 = t2;
                t2 = x;
                s_ = 1.0;
            }
            if (t1 > tmin)
            {
                tmin = t1;
                axis = i;
                sg = s_;
            }
            tmax = min(tmax, t2);
        }
        if (ok && tmin <= tmax && axis < 3u)
        {
            hit = true;
            t = tmin;
            nl = float3(0.0);
            nl[axis] = sg;
        }
    }
    else
    {
        float r = e.x;
        float h = e.y;
        // the cylinder (local y axis)
        float a = ld.x * ld.x + ld.z * ld.z;
        if (a > 1e-12)
        {
            float b = lo.x * ld.x + lo.z * ld.z;
            float c = lo.x * lo.x + lo.z * lo.z - r * r;
            float disc = b * b - a * c;
            if (c > 0.0 && disc >= 0.0)
            {
                float tc = (-b - sqrt(disc)) / a;
                float y = lo.y + tc * ld.y;
                if (tc >= 0.0 && abs(y) <= h)
                {
                    hit = true;
                    t = tc;
                    nl = normalize(float3(lo.x + tc * ld.x, 0.0, lo.z + tc * ld.z));
                }
            }
        }
        // the caps
        for (uint k = 0u; k < 2u; ++k)
        {
            float3 cc = float3(0.0, k == 0u ? -h : h, 0.0);
            float ts;
            if (ray_sphere(lo, ld, cc, r, ts) && ts < t)
            {
                float y = lo.y + ts * ld.y;
                if ((k == 0u && y <= -h) || (k == 1u && y >= h))
                {
                    hit = true;
                    t = ts;
                    nl = normalize(lo + ts * ld - cc);
                }
            }
        }
    }
    n = qrot(rot, nl);
    return hit;
}

// A ray against a collider of a grid (hulls: a sweep of radius 0 with GJK).
bool ray_shape(float3 o, float3 d, float max_t, float3 pos, float4 rot, uint shape, float3 e, Hulls hulls, uint id, out float t, out float3 n)
{
    if (shape != SHAPE_HULL)
        return ray_collider(o, d, pos, rot, shape, e, t, n);
    HullShape h;
    h.count = 0u;
    hulls.get(hulls.handle_of(id), h);
    return cast_collider(o, o, 0.0, d, max_t, 0.0, pos, rot, shape, e, h, t, n);
}

// The first collider of the dynamic grid along a ray, up to `max_t`. `expand`: the largest bounding
// radius in that grid (configure's max_radius). The ray is walked in chunks; each chunk is a box
// query, so the search stops at the first chunk with a hit.
public RayHit raycast_bodies(Region_physics near, Hulls hulls, float3 o, float3 d, float max_t, float expand, uint ignore)
{
    RayHit best;
    best.hit = false;
    best.t = max_t;
    best.normal = float3(0.0);
    best.id = 0xFFFFFFFFu;
    float chunk = 8.0;
    for (float s0 = 0.0; s0 < best.t; s0 += chunk)
    {
        float s1 = min(s0 + chunk, best.t);
        float3 a = o + d * s0;
        float3 b = o + d * s1;
        Query_physics q = near.box(min(a, b) - float3(expand), max(a, b) + float3(expand));
        uint k;
        while (q.next(k))
        {
            uint id = near.id(k);
            if (id == ignore)
                continue;
            float t;
            float3 n;
            if (ray_shape(o, d, best.t, near.Transform_pos(k), near.Transform_rot(k), near.Collider_shape(k), near.Collider_extent(k), hulls, id, t,
                          n) &&
                t < best.t)
            {
                best.hit = true;
                best.t = t;
                best.normal = n;
                best.id = id;
            }
        }
    }
    return best;
}

// The same over the static grid (`expand`: the largest static bounding radius).
public RayHit raycast_statics(Region_static near, Hulls hulls, float3 o, float3 d, float max_t, float expand, uint ignore)
{
    RayHit best;
    best.hit = false;
    best.t = max_t;
    best.normal = float3(0.0);
    best.id = 0xFFFFFFFFu;
    float chunk = 64.0;
    for (float s0 = 0.0; s0 < best.t; s0 += chunk)
    {
        float s1 = min(s0 + chunk, best.t);
        float3 a = o + d * s0;
        float3 b = o + d * s1;
        Query_static q = near.box(min(a, b) - float3(expand), max(a, b) + float3(expand));
        uint k;
        while (q.next(k))
        {
            uint id = near.id(k);
            if (id == ignore)
                continue;
            float t;
            float3 n;
            if (ray_shape(o, d, best.t, near.Transform_pos(k), near.Transform_rot(k), near.Collider_shape(k), near.Collider_extent(k), hulls, id, t,
                          n) &&
                t < best.t)
            {
                best.hit = true;
                best.t = t;
                best.normal = n;
                best.id = id;
            }
        }
    }
    return best;
}

// The first collider along a ray over both grids (statics first: they usually end rays early).
public RayHit raycast(Region_physics bodies, Region_static statics, Hulls hulls, float3 o, float3 d, float max_t, float max_radius,
                      float max_static_radius, uint ignore)
{
    RayHit a = raycast_statics(statics, hulls, o, d, max_t, max_static_radius, ignore);
    RayHit b = raycast_bodies(bodies, hulls, o, d, a.hit ? a.t : max_t, max_radius, ignore);
    return b.hit ? b : a;
}

// ---- shape casts (P3d) ---------------------------------------------------------------------------
// A sphere (a0 == a1) or a capsule (segment a0..a1, radius r) swept along a unit direction. Collider
// shapes are convex and the caster only translates, so the distance along the sweep is a convex
// function of t: conservative advancement (t += gap - skin) reaches the first contact without
// tunneling, and once the distance stops shrinking nothing further along can be hit.

// closest points of segments a0..a1 and b0..b1 (parameters s on a, t on b)
public void closest_segments(float3 a0, float3 a1, float3 b0, float3 b1, out float s, out float t)
{
    float3 da = a1 - a0;
    float3 db = b1 - b0;
    float3 r = a0 - b0;
    float la = dot(da, da);
    float lb = dot(db, db);
    float e = dot(da, db);
    float f1 = dot(da, r);
    float f2 = dot(db, r);
    float den = la * lb - e * e;
    s = den > 1e-12 ? clamp((e * f2 - f1 * lb) / den, 0.0, 1.0) : 0.0;
    t = clamp((e * s + f2) / max(lb, 1e-12), 0.0, 1.0);
    s = clamp((e * t - f1) / max(la, 1e-12), 0.0, 1.0);
}

// signed distance from p to a box (center c, rotation q, half extents h); n points from the box to p
public float box_distance(float3 p, float3 c, float4 q, float3 h, out float3 n)
{
    float3 l = qinvrot(q, p - c);
    float3 d = l - clamp(l, -h, h);
    float dd = dot(d, d);
    if (dd > 1e-12)
    {
        float len = sqrt(dd);
        n = qrot(q, d / len);
        return len;
    }
    // inside: the nearest face
    float3 gap = h - abs(l);
    uint i = gap.x < gap.y ? (gap.x < gap.z ? 0u : 2u) : (gap.y < gap.z ? 1u : 2u);
    float3 nl = float3(0.0);
    nl[i] = l[i] >= 0.0 ? 1.0 : -1.0;
    n = qrot(q, nl);
    return -gap[i];
}

// Distance from segment a0..a1 to a collider surface (negative inside); n points from the collider
// to the segment.
public float segment_distance(float3 a0, float3 a1, float3 pos, float4 rot, uint shape, float3 e, out float3 n)
{
    if (shape == SHAPE_BOX)
    {
        // the distance to a convex set is convex along the segment: ternary search
        float lo = 0.0;
        float hi = 1.0;
        float3 dummy;
        for (uint it = 0u; it < 24u; ++it)
        {
            float m1 = lo + (hi - lo) / 3.0;
            float m2 = hi - (hi - lo) / 3.0;
            if (box_distance(lerp(a0, a1, m1), pos, rot, e, dummy) < box_distance(lerp(a0, a1, m2), pos, rot, e, dummy))
                hi = m2;
            else
                lo = m1;
        }
        return box_distance(lerp(a0, a1, 0.5 * (lo + hi)), pos, rot, e, n);
    }
    float3 b0 = pos;
    float3 b1 = pos;
    if (shape == SHAPE_CAPSULE)
        capsule_segment(pos, rot, e.y, b0, b1);
    float s, t;
    closest_segments(a0, a1, b0, b1, s, t);
    float3 d = lerp(a0, a1, s) - lerp(b0, b1, t);
    float len = length(d);
    n = len > 1e-9 ? d / len : float3(0.0, 1.0, 0.0);
    return len - e.x;
}

// Sweeps the caster along unit d up to max_t against one collider and stops where the gap is
// `skin`; t and the collider normal there. Touching but not approaching is not a hit.
public bool cast_collider(float3 a0, float3 a1, float r, float3 d, float max_t, float skin, float3 pos, float4 rot, uint shape, float3 e,
                          HullShape h, out float t, out float3 n)
{
    t = 0.0;
    n = float3(0.0, 1.0, 0.0);
    if (shape == SHAPE_HULL)
    {
        Proxy A;
        A.n = 2u;
        A.r = r;
        A.p[0] = a0;
        A.p[1] = a1;
        return cast_proxy(A, make_proxy(pos, rot, shape, e, h), d, max_t, skin, t, n);
    }
    for (uint it = 0u; it < 32u; ++it)
    {
        float gap = segment_distance(a0 + t * d, a1 + t * d, pos, rot, shape, e, n) - r;
        if (dot(n, d) >= -1e-4)
            return false; // the distance only grows from here
        if (gap <= skin + 1e-4)
            return true;
        t += gap - skin;
        if (t > max_t)
            return false;
    }
    return false; // a grazing pass that never closed in
}

// Sweeps proxy A along unit d against proxy B by GJK distances (any convex shapes); t where the gap
// is `skin` and the normal from B to A there. A sweep that starts inside B does not hit it.
public bool cast_proxy(Proxy A, Proxy B, float3 d, float max_t, float skin, out float t, out float3 n)
{
    t = 0.0;
    n = float3(0.0, 1.0, 0.0);
    // near the origin, as in collide_proxies
    float3 origin = A.p[0];
    Proxy B0 = B;
    for (uint i = 0u; i < B0.n; ++i)
        B0.p[i] -= origin;
    Proxy At = A;
    bool hit = false;
    for (uint it = 0u; it < 32u; ++it)
    {
        for (uint i = 0u; i < A.n; ++i)
            At.p[i] = A.p[i] - origin + t * d;
        Distance g = gjk(At, B0);
        if (g.overlap || g.dist < 1e-6)
        {
            hit = it > 0u; // reached the surface (skin 0); starting inside misses
            break;
        }
        n = (g.pa - g.pb) / g.dist;
        float gap = g.dist - A.r - B.r;
        if (dot(n, d) >= -1e-4)
            return false;
        if (gap <= skin + 1e-4)
        {
            hit = true;
            break;
        }
        t += gap - skin;
        if (t > max_t)
            return false;
    }
    if (!hit)
        return false;
    // the normal from a little way back: at the contact the distance is tiny and the closest points'
    // difference is mostly rounding
    for (uint i = 0u; i < A.n; ++i)
        At.p[i] = A.p[i] - origin + (t - 0.02) * d;
    Distance g = gjk(At, B0);
    if (!g.overlap && g.dist > 1e-6)
        n = (g.pa - g.pb) / g.dist;
    return true;
}

// The first static hit by sweeping proxy A (any shape; `bound`: its bounding radius about A.p's
// reference `center`) along unit d (continuous collision of boxes and hulls).
public RayHit cast_statics_proxy(Region_static near, Hulls hulls, Proxy A, float3 center, float bound, float3 d, float max_t, float skin,
                                 float expand, uint ignore)
{
    RayHit best;
    best.hit = false;
    best.t = max_t;
    best.normal = float3(0.0);
    best.id = 0xFFFFFFFFu;
    float pad = bound + expand;
    float3 lo = min(center, center + d * max_t);
    float3 hi = max(center, center + d * max_t);
    Query_static q = near.box(lo - float3(pad), hi + float3(pad));
    float3 mid = center + 0.5 * max_t * d;
    float reach = 0.5 * max_t + bound + AABB_MARGIN;
    uint k;
    while (q.next(k))
    {
        uint id = near.id(k);
        if (id == ignore)
            continue;
        uint shape = near.Collider_shape(k);
        float3 pos = near.Transform_pos(k);
        float4 rot = near.Transform_rot(k);
        float3 e = near.Collider_extent(k);
        HullShape h;
        h.count = 0u;
        if (shape == SHAPE_HULL)
            hulls.get(hulls.handle_of(id), h);
        // a large box only near the sweep (float precision, see box_proxy_near)
        Proxy B = shape == SHAPE_BOX ? box_proxy_near(pos, rot, e, mid, reach) : make_proxy(pos, rot, shape, e, h);
        float t;
        float3 n;
        if (cast_proxy(A, B, d, best.t, skin, t, n) && (!best.hit || t < best.t))
        {
            best.hit = true;
            best.t = t;
            best.normal = n;
            best.id = id;
        }
    }
    return best;
}

// The first collider of the dynamic grid hit by a sweep (`expand`: the grid largest bounding radius).
public RayHit cast_bodies(Region_physics near, Hulls hulls, float3 a0, float3 a1, float r, float3 d, float max_t, float skin, float expand,
                         uint ignore)
{
    RayHit best;
    best.hit = false;
    best.t = max_t;
    best.normal = float3(0.0);
    best.id = 0xFFFFFFFFu;
    float pad = r + expand;
    float chunk = 8.0;
    for (float s0 = 0.0; s0 < best.t; s0 += chunk)
    {
        float s1 = min(s0 + chunk, best.t);
        float3 lo = min(min(a0, a1) + d * s0, min(a0, a1) + d * s1);
        float3 hi = max(max(a0, a1) + d * s0, max(a0, a1) + d * s1);
        Query_physics q = near.box(lo - float3(pad), hi + float3(pad));
        uint k;
        while (q.next(k))
        {
            uint id = near.id(k);
            if (id == ignore)
                continue;
            float t;
            float3 n;
            uint shape = near.Collider_shape(k);
            HullShape h;
            h.count = 0u;
            if (shape == SHAPE_HULL)
                hulls.get(hulls.handle_of(id), h);
            if (cast_collider(a0, a1, r, d, best.t, skin, near.Transform_pos(k), near.Transform_rot(k), shape, near.Collider_extent(k), h, t, n) &&
                (!best.hit || t < best.t))
            {
                best.hit = true;
                best.t = t;
                best.normal = n;
                best.id = id;
            }
        }
    }
    return best;
}

// The same over the static grid.
public RayHit cast_statics(Region_static near, Hulls hulls, float3 a0, float3 a1, float r, float3 d, float max_t, float skin, float expand,
                          uint ignore)
{
    RayHit best;
    best.hit = false;
    best.t = max_t;
    best.normal = float3(0.0);
    best.id = 0xFFFFFFFFu;
    float pad = r + expand;
    float chunk = 64.0;
    for (float s0 = 0.0; s0 < best.t; s0 += chunk)
    {
        float s1 = min(s0 + chunk, best.t);
        float3 lo = min(min(a0, a1) + d * s0, min(a0, a1) + d * s1);
        float3 hi = max(max(a0, a1) + d * s0, max(a0, a1) + d * s1);
        Query_static q = near.box(lo - float3(pad), hi + float3(pad));
        uint k;
        while (q.next(k))
        {
            uint id = near.id(k);
            if (id == ignore)
                continue;
            float t;
            float3 n;
            uint shape = near.Collider_shape(k);
            HullShape h;
            h.count = 0u;
            if (shape == SHAPE_HULL)
                hulls.get(hulls.handle_of(id), h);
            if (cast_collider(a0, a1, r, d, best.t, skin, near.Transform_pos(k), near.Transform_rot(k), shape, near.Collider_extent(k), h, t, n) &&
                (!best.hit || t < best.t))
            {
                best.hit = true;
                best.t = t;
                best.normal = n;
                best.id = id;
            }
        }
    }
    return best;
}

// The first collider over both grids hit by a sphere (a0 == a1) or capsule sweep.
public RayHit shape_cast(Region_physics bodies, Region_static statics, Hulls hulls, float3 a0, float3 a1, float r, float3 d, float max_t,
                         float skin, float max_radius, float max_static_radius, uint ignore)
{
    RayHit a = cast_statics(statics, hulls, a0, a1, r, d, max_t, skin, max_static_radius, ignore);
    RayHit b = cast_bodies(bodies, hulls, a0, a1, r, d, a.hit ? a.t : max_t, skin, max_radius, ignore);
    return b.hit ? b : a;
}

// ---- character mover (P3d) -----------------------------------------------------------------------
// A kinematic capsule (axis y) moved by collide-and-slide against bodies and statics: horizontal
// movement with step-up, then vertical movement, then a snap down that keeps it on slopes and stairs.
// It is not a body: bodies do not see it and it does not push them.
public static const float CHARACTER_SKIN = 0.01;

public struct Move
{
    public float3 pos;
    public bool grounded;
    public float3 ground_normal;
    public bool ceiling;
};

public struct Mover
{
    public Region_physics bodies;
    public Region_static statics;
    public Hulls hulls;
    public float radius;       // capsule
    public float half_height;
    public float min_ground_y; // walkable: a surface normal with at least this y (cos of the max slope)
    public float max_radius;
    public float max_static_radius;
    public uint ignore;

    public RayHit cast(float3 p, float3 d, float len)
    {
        float3 up = float3(0.0, half_height, 0.0);
        return shape_cast(bodies, statics, hulls, p - up, p + up, radius, d, len, CHARACTER_SKIN, max_radius, max_static_radius, ignore);
    }

    // The face under a contact: the rounded bottom meets ledges and stair edges with tilted normals;
    // a short ray down just inside the contact finds the face it stands on.
    public float3 surface_normal(float3 center, float3 n)
    {
        if (n.y >= min_ground_y || n.y <= 0.0)
            return n;
        float3 foot = center - float3(0.0, half_height, 0.0) - n * radius;
        float3 inward = normalize(float3(-n.x, 0.0, -n.z));
        RayHit h = raycast(bodies, statics, hulls, foot + inward * 0.02 + float3(0.0, 0.05, 0.0), float3(0.0, -1.0, 0.0), 0.1, max_radius,
                           max_static_radius, ignore);
        return h.hit ? h.normal : n;
    }

    // moves by delta, sliding along up to 4 surfaces; horizontal moves treat steep surfaces as
    // vertical walls (no climbing them), vertical moves stop on walkable ground (no sliding down it)
    public float3 slide(float3 p, float3 delta, bool horizontal, inout Move m)
    {
        for (uint i = 0u; i < 4u; ++i)
        {
            float len = length(delta);
            if (len < 1e-5)
                break;
            float3 d = delta / len;
            RayHit h = cast(p, d, len);
            if (!h.hit)
            {
                p += delta;
                break;
            }
            p += d * h.t;
            float3 rest = delta - d * h.t;
            float3 n = h.normal;
            float3 ground = horizontal ? n : surface_normal(p, n);
            bool walkable = ground.y >= min_ground_y;
            if (walkable)
            {
                m.grounded = true;
                m.ground_normal = ground;
            }
            if (n.y < -0.7)
                m.ceiling = true;
            if (!horizontal && walkable)
                break;
            if (horizontal && !walkable)
            {
                float3 w = float3(n.x, 0.0, n.z);
                float lw = length(w);
                if (lw > 1e-4)
                    n = w / lw;
            }
            delta = rest - n * min(dot(rest, n), 0.0);
        }
        return p;
    }
};

// Moves a character at `pos` by `delta`. `step`: the highest ledge it climbs (and the snap-down
// distance) while `was_grounded`.
public Move move_character(Mover mv, float3 pos, float3 delta, float step, bool was_grounded)
{
    Move m;
    m.grounded = false;
    m.ground_normal = float3(0.0, 1.0, 0.0);
    m.ceiling = false;
    float3 hz = float3(delta.x, 0.0, delta.z);
    float want = length(hz);
    float3 p = mv.slide(pos, hz, true, m);
    // blocked: try again from `step` higher, then settle down onto what is there
    if (was_grounded && step > 0.0 && want > 1e-5 && dot(p - pos, hz) / want < want - 1e-4)
    {
        RayHit up = mv.cast(pos, float3(0.0, 1.0, 0.0), step);
        float rise = up.hit ? up.t : step;
        Move sm = m;
        float3 q = mv.slide(pos + float3(0.0, rise, 0.0), hz, true, sm);
        RayHit down = mv.cast(q, float3(0.0, -1.0, 0.0), rise);
        q.y -= down.hit ? down.t : rise;
        float3 ground = down.hit ? mv.surface_normal(q, down.normal) : float3(0.0);
        // the foot must land at most `step` above where it was (a rounded bottom raised by `step`
        // reaches over higher edges)
        float foot = q.y - mv.half_height - down.normal.y * mv.radius;
        float bottom = pos.y - mv.half_height - mv.radius;
        if (ground.y >= mv.min_ground_y && foot - bottom <= step && dot(q - pos, hz) > dot(p - pos, hz) + 1e-4)
        {
            p = q;
            m = sm;
            m.grounded = true;
            m.ground_normal = ground;
        }
    }
    p = mv.slide(p, float3(0.0, delta.y, 0.0), false, m);
    // keep contact walking down slopes and stairs
    if (!m.grounded && was_grounded && delta.y <= 0.0 && step > 0.0)
    {
        RayHit h = mv.cast(p, float3(0.0, -1.0, 0.0), step);
        float3 ground = h.hit ? mv.surface_normal(p - float3(0.0, h.t, 0.0), h.normal) : float3(0.0);
        if (ground.y >= mv.min_ground_y)
        {
            p.y -= h.t;
            m.grounded = true;
            m.ground_normal = ground;
        }
    }
    m.pos = p;
    return m;
}

// ---- kinematic bodies (spec 09 §5) ---------------------------------------------------------------
// A kinematic body (the `Kinematic` tag, zero inverse mass) moves by the velocity in Body.state:
// row 0 linear, row 1 angular. Animation resolvers set the velocities that reach their targets in
// the next world step `dt` (Frame.dt_of(CLOCK_WORLD)), so the body follows its animation exactly,
// pushes dynamic bodies and keeps its own clock's speed in bullet time.
public float3 kinematic_velocity(float3 pos, float3 target, float dt) { return dt > 0.0 ? (target - pos) / dt : float3(0.0); }

// Angular velocity turning `rot` into `target` in `dt` (the shorter way).
public float3 kinematic_spin(float4 rot, float4 target, float dt)
{
    float4 dq = qmul(target, float4(-rot.xyz, rot.w));
    if (dq.w < 0.0)
        dq = -dq;
    float s = length(dq.xyz);
    if (dt <= 0.0 || s < 1.0e-9)
        return float3(0.0);
    return dq.xyz * (2.0 * atan2(s, dq.w) / (s * dt));
}
