// The physics module's kernels (spec 15 C2):
//   hull_build  the convex hull of a point set (incremental, interior points dropped) and its body
//               frame: mass properties from tetrahedra, principal axes by Jacobi rotations, the
//               vertices in the frame (origin at the center of mass, axes along the principal
//               axes, so the solver's diagonal inertia applies), the inner sphere radius (the
//               continuous collision core), the bounding extent and radius.
// Double precision throughout, like the solver's expectations of a well-conditioned frame.
import fabric;
import schema;
import kernel;

static const uint HULL_MAX_POINTS = 64u;   // the HullPoint blobs the solver takes
static const uint HULL_ERR_FEW = 1u;       // fewer than 4 points
static const uint HULL_ERR_FLAT = 2u;      // no volume
static const uint HULL_ERR_MANY = 3u;      // more than HULL_MAX_POINTS vertices

// The body frame in the input frame: input = rotation * body + center.
public struct HullInfo
{
    float3 center;
    float4 rotation;
    float volume;     // per unit density: mass = density * volume
    float3 inertia;   // principal moments per unit density
    float inner;      // radius of the largest sphere at the center inside the hull
    float3 extent;    // largest |coordinate| per axis (body frame)
    float radius;     // bounding sphere radius about the center of mass
};

double3 hull_p(In<float3> pts, uint i)
{
    float3 p = pts[i];
    return double3(double(p.x), double(p.y), double(p.z));
}

double3 hull_cross(double3 a, double3 b) { return double3(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x); }
double hull_dot(double3 a, double3 b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
double hull_len(double3 a) { return sqrt(hull_dot(a, a)); }

// Signed distance of x above the plane of triangle (a, b, c) (outward normal by winding).
double hull_above(double3 a, double3 b, double3 c, double3 x)
{
    double3 n = hull_cross(b - a, c - a);
    double l = hull_len(n);
    return l == 0.0 ? 0.0 : hull_dot(n, x - a) / l;
}

double hull_face_above(Flat<double3> pts, uint3 f, double3 x) { return hull_above(pts[f.x], pts[f.y], pts[f.z], x); }

// Quaternion (x, y, z, w) of a rotation matrix given by rows.
float4 hull_quat(double3x3 m)
{
    double tr = m[0][0] + m[1][1] + m[2][2];
    double4 q;
    if (tr > 0.0)
    {
        double s = sqrt(tr + 1.0) * 2.0;
        q = double4((m[2][1] - m[1][2]) / s, (m[0][2] - m[2][0]) / s, (m[1][0] - m[0][1]) / s, 0.25 * s);
    }
    else if (m[0][0] > m[1][1] && m[0][0] > m[2][2])
    {
        double s = sqrt(1.0 + m[0][0] - m[1][1] - m[2][2]) * 2.0;
        q = double4(0.25 * s, (m[0][1] + m[1][0]) / s, (m[0][2] + m[2][0]) / s, (m[2][1] - m[1][2]) / s);
    }
    else if (m[1][1] > m[2][2])
    {
        double s = sqrt(1.0 + m[1][1] - m[0][0] - m[2][2]) * 2.0;
        q = double4((m[0][1] + m[1][0]) / s, 0.25 * s, (m[1][2] + m[2][1]) / s, (m[0][2] - m[2][0]) / s);
    }
    else
    {
        double s = sqrt(1.0 + m[2][2] - m[0][0] - m[1][1]) * 2.0;
        q = double4((m[0][2] + m[2][0]) / s, (m[1][2] + m[2][1]) / s, 0.25 * s, (m[1][0] - m[0][1]) / s);
    }
    double l = sqrt(q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w);
    return float4(float(q.x / l), float(q.y / l), float(q.z / l), float(q.w / l));
}

// Eigen decomposition of a symmetric 3x3 matrix by Jacobi rotations: `a` ends diagonal (the
// eigenvalues), `v` holds the eigenvectors as columns.
void hull_jacobi(inout double3x3 a, out double3x3 v)
{
    v = double3x3(1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0);
    for (uint it = 0u; it < 50u; ++it)
    {
        uint p = 0u, q = 1u;
        double big = 0.0;
        for (uint k = 0u; k < 3u; ++k)
        {
            uint i = k == 2u ? 1u : 0u, j = k == 0u ? 1u : 2u; // (0, 1), (0, 2), (1, 2)
            if (abs(a[i][j]) > big)
            {
                p = i;
                q = j;
                big = abs(a[i][j]);
            }
        }
        if (big < 1e-15 * max(abs(a[0][0]) + abs(a[1][1]) + abs(a[2][2]), 1e-300))
            break;
        // the rotation in the (p, q) plane that zeroes a[p][q] (A' = J^T A J)
        double theta = 0.5 * (a[q][q] - a[p][p]) / a[p][q];
        double t = (theta < 0.0 ? -1.0 : 1.0) / (abs(theta) + sqrt(theta * theta + 1.0));
        double c = 1.0 / sqrt(t * t + 1.0);
        double s = t * c;
        double3x3 b = a;
        for (uint k = 0u; k < 3u; ++k)
        {
            b[k][p] = c * a[k][p] - s * a[k][q];
            b[k][q] = s * a[k][p] + c * a[k][q];
        }
        a = b;
        for (uint k = 0u; k < 3u; ++k)
        {
            b[p][k] = c * a[p][k] - s * a[q][k];
            b[q][k] = s * a[p][k] + c * a[q][k];
        }
        a = b;
        for (uint k = 0u; k < 3u; ++k)
        {
            double x = v[k][p], y = v[k][q];
            v[k][p] = c * x - s * y;
            v[k][q] = s * x + c * y;
        }
    }
}

// The hull of `input`: `points` (body frame, in input order), `triangles` over them (counter-
// clockwise seen from outside), `info`. Working arrays: the points in double precision, the faces
// over input indices, per-face visibility, the horizon edges, the input-to-vertex map. All flat
// (random access at base + i * stride), sized for the worst case up front: a hull of n points has
// at most 2n - 4 faces.
[Kernel("hull_build")]
uint hull_build(In<float3> input, Flat<float3> points, Flat<uint3> triangles, Out<HullInfo> info, Flat<double3> points_d, Flat<uint3> faces,
                Flat<uint> visible, Flat<uint2> edges, Flat<uint> remap)
{
    uint n = input.count();
    if (n < 4u)
        return HULL_ERR_FEW;
    // ask for everything before giving up: one restart makes room for all of it
    uint nf_max = 2u * n;
    bool room = points_d.resize(n);
    room = faces.reserve(4u * nf_max) && room;
    room = visible.reserve(nf_max) && room;
    room = edges.reserve(3u * nf_max) && room;
    room = remap.reserve(n) && room;
    room = points.reserve(n) && room;
    room = triangles.reserve(nf_max) && room;
    if (!room)
        return 0u;
    Flat<double3> P = points_d;
    double scale = 1e-9;
    for (uint i = 0u; i < n; ++i)
    {
        double3 p = hull_p(input, i);
        P[i] = p;
        scale = max(scale, max(abs(p.x), max(abs(p.y), abs(p.z))));
    }
    double eps = 1e-7 * scale;
    // the starting tetrahedron: the lowest x (first), the farthest from it, from that line, from
    // that plane (last of equals)
    uint i0 = 0u;
    for (uint i = 1u; i < n; ++i)
        if (P.get(i).x < P.get(i0).x)
            i0 = i;
    double3 p0 = P.get(i0);
    uint i1 = 0u;
    for (uint i = 1u; i < n; ++i)
        if (hull_len(P.get(i) - p0) >= hull_len(P.get(i1) - p0))
            i1 = i;
    double3 d1 = P.get(i1) - p0;
    uint i2 = 0u;
    for (uint i = 1u; i < n; ++i)
        if (hull_len(hull_cross(d1, P.get(i) - p0)) >= hull_len(hull_cross(d1, P.get(i2) - p0)))
            i2 = i;
    double3 nrm = hull_cross(d1, P.get(i2) - p0);
    uint i3 = 0u;
    for (uint i = 1u; i < n; ++i)
        if (abs(hull_dot(nrm, P.get(i) - p0)) >= abs(hull_dot(nrm, P.get(i3) - p0)))
            i3 = i;
    if (hull_len(d1) < eps || hull_len(hull_cross(d1, P.get(i2) - p0)) < eps * scale
        || abs(hull_dot(nrm, P.get(i3) - p0)) < eps * scale * scale)
        return HULL_ERR_FLAT;
    double3 ctr = (p0 + P.get(i1) + P.get(i2) + P.get(i3)) / 4.0;
    faces.clear();
    uint3 start[4] = { uint3(i0, i1, i2), uint3(i0, i3, i1), uint3(i0, i2, i3), uint3(i1, i3, i2) };
    for (uint k = 0u; k < 4u; ++k)
    {
        uint3 f = start[k];
        faces.push(hull_face_above(P, f, ctr) > 0.0 ? uint3(f.x, f.z, f.y) : f);
    }
    for (uint k = 0u; k < n; ++k)
    {
        if (k == i0 || k == i1 || k == i2 || k == i3)
            continue;
        double3 x = P[k];
        uint nf = faces.count();
        // room for this step: visibility per face, up to 3 horizon edges per visible face, the
        // kept faces and the new ones; then views (the arrays take no chunks below)
        // (sized up front; checked anyway, a degenerate input may exceed the bound)
        bool step = visible.resize(nf);
        step = edges.reserve(3u * nf) && step;
        step = faces.reserve(4u * nf) && step;
        if (!step)
            return 0u;
        Flat<uint3> F = faces;
        Flat<uint> V = visible;
        Flat<uint2> E = edges;
        bool any = false;
        for (uint f = 0u; f < nf; ++f)
        {
            bool v = hull_face_above(P, F[f], x) > eps;
            V[f] = v ? 1u : 0u;
            any = any || v;
        }
        if (!any)
            continue; // inside
        // the horizon: edges of visible faces not shared with another visible face
        uint ne = 0u;
        for (uint f = 0u; f < nf; ++f)
        {
            if (V[f] == 0u)
                continue;
            uint3 t = F[f];
            uint2 es[3] = { uint2(t.x, t.y), uint2(t.y, t.z), uint2(t.z, t.x) };
            for (uint e = 0u; e < 3u; ++e)
            {
                uint found = 0xFFFFFFFFu;
                for (uint j = 0u; j < ne; ++j)
                {
                    uint2 o = E[j];
                    if (o.x == es[e].y && o.y == es[e].x)
                    {
                        found = j;
                        break;
                    }
                }
                if (found == 0xFFFFFFFFu)
                {
                    E[ne] = es[e];
                    ne += 1u;
                }
                else
                {
                    ne -= 1u;
                    E[found] = E[ne];
                }
            }
        }
        // drop the visible faces, cone the horizon to the new point
        uint w = 0u;
        for (uint f = 0u; f < nf; ++f)
        {
            if (V[f] == 0u)
            {
                F[w] = F[f];
                w += 1u;
            }
        }
        for (uint j = 0u; j < ne; ++j)
            F[w + j] = uint3(E[j].x, E[j].y, k);
        faces.resize(w + ne);
    }

    // the vertices: input points on a face, in input order
    if (!remap.resize(n))
        return 0u;
    Flat<uint> R = remap;
    Flat<uint3> F = faces;
    for (uint i = 0u; i < n; ++i)
        R[i] = 0xFFFFFFFFu;
    uint nf = faces.count();
    for (uint f = 0u; f < nf; ++f)
    {
        uint3 t = F[f];
        R[t.x] = 0u;
        R[t.y] = 0u;
        R[t.z] = 0u;
    }
    uint nv = 0u;
    double3 r0 = double3(0.0);
    for (uint i = 0u; i < n; ++i)
    {
        if (R[i] == 0xFFFFFFFFu)
            continue;
        R[i] = nv;
        nv += 1u;
        r0 += P.get(i);
    }
    if (nv > HULL_MAX_POINTS)
        return HULL_ERR_MANY;
    r0 /= double(nv);

    // mass properties from tetrahedra to the reference point r0 inside
    double vol = 0.0;
    double3 com = double3(0.0);
    double3x3 cov = double3x3(0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for (uint f = 0u; f < nf; ++f)
    {
        uint3 t = F[f];
        double3 a = P.get(t.x) - r0, b = P.get(t.y) - r0, c = P.get(t.z) - r0;
        double v = hull_dot(a, hull_cross(b, c)) / 6.0;
        vol += v;
        double3 s = a + b + c;
        com += v * s / 4.0;
        for (uint i = 0u; i < 3u; ++i)
            for (uint j = 0u; j < 3u; ++j)
                cov[i][j] += v / 20.0 * (a[i] * a[j] + b[i] * b[j] + c[i] * c[j] + s[i] * s[j]);
    }
    com /= vol;
    double tr = 0.0;
    for (uint k = 0u; k < 3u; ++k)
        tr += cov[k][k] - vol * com[k] * com[k];
    double3x3 inertia;
    for (uint i = 0u; i < 3u; ++i)
    {
        for (uint j = 0u; j < 3u; ++j)
        {
            double c = cov[i][j] - vol * com[i] * com[j];
            inertia[i][j] = i == j ? tr - c : -c;
        }
    }
    double3x3 r;
    hull_jacobi(inertia, r);
    // a proper rotation (columns: the principal axes)
    double3 c0 = double3(r[0][0], r[1][0], r[2][0]), c1 = double3(r[0][1], r[1][1], r[2][1]), c2 = double3(r[0][2], r[1][2], r[2][2]);
    if (hull_dot(c0, hull_cross(c1, c2)) < 0.0)
    {
        for (uint k = 0u; k < 3u; ++k)
            r[k][2] = -r[k][2];
    }
    double3 center = r0 + com;

    // the vertices in the body frame: R^T (x - center)
    if (!points.resize(nv) || !triangles.resize(nf))
        return 0u;
    Flat<float3> PO = points;
    Flat<uint3> TO = triangles;
    for (uint i = 0u; i < n; ++i)
    {
        if (R[i] == 0xFFFFFFFFu)
            continue;
        double3 d = P.get(i) - center;
        double3 b = double3(r[0][0] * d.x + r[1][0] * d.y + r[2][0] * d.z, r[0][1] * d.x + r[1][1] * d.y + r[2][1] * d.z,
                            r[0][2] * d.x + r[1][2] * d.y + r[2][2] * d.z);
        PO[R[i]] = float3(float(b.x), float(b.y), float(b.z));
    }
    HullInfo h;
    h.inner = 0.0;
    double inner = 1e300;
    for (uint f = 0u; f < nf; ++f)
    {
        uint3 t = F[f];
        uint3 m = uint3(R[t.x], R[t.y], R[t.z]);
        TO[f] = m;
        float3 fa = PO[m.x], fb = PO[m.y], fc = PO[m.z];
        double3 qa = double3(double(fa.x), double(fa.y), double(fa.z));
        double3 qb = double3(double(fb.x), double(fb.y), double(fb.z));
        double3 qc = double3(double(fc.x), double(fc.y), double(fc.z));
        double3 nn = hull_cross(qb - qa, qc - qa);
        inner = min(inner, hull_dot(nn, qa) / hull_len(nn));
    }
    h.center = float3(float(center.x), float(center.y), float(center.z));
    h.rotation = hull_quat(r);
    h.volume = float(vol);
    h.inertia = float3(float(inertia[0][0]), float(inertia[1][1]), float(inertia[2][2]));
    h.inner = float(max(inner, 0.0));
    h.extent = float3(0.0);
    h.radius = 0.0;
    for (uint i = 0u; i < nv; ++i)
    {
        float3 p = PO[i];
        h.extent = max(h.extent, abs(p));
        h.radius = max(h.radius, length(p));
    }
    info.clear();
    info.push(h);
    return 0u;
}
