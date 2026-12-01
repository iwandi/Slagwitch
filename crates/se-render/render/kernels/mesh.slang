// The render module's kernels (spec 07 §6.1, spec 11 §3, spec 15 C3): generated meshes and
// meshlets.
//   mesh_box, mesh_rounded_box, mesh_sphere, mesh_capsule, mesh_plane, mesh_convex, mesh_lathe
//                     indexed triangle meshes (MeshVertex, counter-clockwise front faces)
//   mesh_outline      the points of an outline shape (star, polygon, circle, rounded rectangle)
//   mesh_ribbon       the outline of a mitered strip along a polyline, as polygons
//   mesh_triangulate  polygons with holes (nesting decides) to counter-clockwise triangles
//   mesh_extrude      a prism over polygons with holes: caps (triangulated) and sides
//   meshlet_build     greedy meshlets (<= 64 vertices, <= 124 triangles) with bounding spheres
//                     and normal cones, groups of 32, the mesh's bounding sphere
// Polygons travel as one point array and the end offset of every polygon. Meshes and the polygon
// work use flat arrays (random access); the meshlet outputs grow in chunks.
import fabric;
import schema;
import kernel;

static const float MESH_PI = 3.14159265358979323846;
static const float MESH_TAU = 6.28318530717958647692;
static const float MESH_FLT_MAX = 3.402823466e+38;
static const uint MESH_NONE = 0xFFFFFFFFu;
static const uint MESHLET_VERTICES = 64u;
static const uint MESHLET_TRIANGLES = 124u;
static const uint MESH_GROUP_MESHLETS = 32u;

// ---- helpers ----------------------------------------------------------------------------------
// normalized, or zero (meshes)
float3 mesh_norm0(float3 a)
{
    float l = sqrt(dot(a, a));
    return l > 0.0 ? a / l : float3(0.0);
}
// normalized with a floor on the length (generators)
float3 mesh_norm(float3 a)
{
    float l = max(sqrt(dot(a, a)), 1e-20);
    return a / l;
}
float3 mesh_cross(float3 a, float3 b) { return float3(a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x); }
float mesh_dot(float3 a, float3 b) { return a.x * b.x + a.y * b.y + a.z * b.z; }

uint mesh_vertex(Flat<MeshVertex> v, float3 pos, float3 n)
{
    MeshVertex x;
    x.pos = pos;
    x.normal = n;
    x.uv = float2(0.0);
    x.tangent = float4(0.0);
    return v.push(x);
}

void mesh_tri(Flat<uint> idx, uint a, uint b, uint c)
{
    idx.push(a);
    idx.push(b);
    idx.push(c);
}

// Orients every triangle from `first` on so its geometric normal agrees with its vertex normals.
void mesh_fix_winding(Flat<MeshVertex> v, Flat<uint> idx, uint first)
{
    for (uint t = first; t + 2u < idx.count(); t += 3u)
    {
        MeshVertex a = v[idx[t]], b = v[idx[t + 1u]], c = v[idx[t + 2u]];
        float3 g = mesh_cross(b.pos - a.pos, c.pos - a.pos);
        float3 n = a.normal + b.normal + c.normal;
        if (mesh_dot(g, n) < 0.0)
        {
            uint x = idx[t + 1u];
            idx[t + 1u] = idx[t + 2u];
            idx[t + 2u] = x;
        }
    }
}

// Scales positions by s and normals by 1 / s (renormalized).
void mesh_scale(Flat<MeshVertex> v, uint first, float3 s)
{
    for (uint i = first; i < v.count(); ++i)
    {
        MeshVertex x = v[i];
        x.pos = x.pos * s;
        x.normal = mesh_norm(x.normal / s);
        v[i] = x;
    }
}

// The triangle (a, b, c) of vertices in `v`, turned so its normal points along `out`.
void mesh_oriented(Flat<MeshVertex> v, Flat<uint> idx, uint a, uint b, uint c, float3 out)
{
    float3 pa = v[a].pos, pb = v[b].pos, pc = v[c].pos;
    if (mesh_dot(mesh_cross(pb - pa, pc - pa), out) < 0.0)
        mesh_tri(idx, a, c, b);
    else
        mesh_tri(idx, a, b, c);
}

// ---- primitives -------------------------------------------------------------------------------
// A box of `size` (the unit cube scaled: 24 vertices, flat normals); size.x < 0: the unit cube
// unscaled.
[Kernel("mesh_box")]
void mesh_box(float3 size, Flat<MeshVertex> vertices, Flat<uint> indices)
{
    float3 fn[6] = { float3(1.0, 0.0, 0.0), float3(-1.0, 0.0, 0.0), float3(0.0, 1.0, 0.0), float3(0.0, -1.0, 0.0), float3(0.0, 0.0, 1.0),
                     float3(0.0, 0.0, -1.0) };
    float3 fu[6] = { float3(0.0, 1.0, 0.0), float3(0.0, 1.0, 0.0), float3(0.0, 0.0, -1.0), float3(0.0, 0.0, 1.0), float3(0.0, 1.0, 0.0),
                     float3(0.0, 1.0, 0.0) };
    float3 fr[6] = { float3(0.0, 0.0, -1.0), float3(0.0, 0.0, 1.0), float3(1.0, 0.0, 0.0), float3(1.0, 0.0, 0.0), float3(1.0, 0.0, 0.0),
                     float3(-1.0, 0.0, 0.0) };
    float2 uv[4] = { float2(-1.0, -1.0), float2(1.0, -1.0), float2(1.0, 1.0), float2(-1.0, 1.0) };
    for (uint f = 0u; f < 6u; ++f)
    {
        uint b = vertices.count();
        for (uint k = 0u; k < 4u; ++k)
            mesh_vertex(vertices, 0.5 * (fn[f] + uv[k].x * fr[f] + uv[k].y * fu[f]), fn[f]);
        mesh_tri(indices, b, b + 1u, b + 2u);
        mesh_tri(indices, b, b + 2u, b + 3u);
    }
    mesh_fix_winding(vertices, indices, 0u);
    if (size.x >= 0.0)
        mesh_scale(vertices, 0u, size);
}

// A UV sphere of `radius` (< 0: the unit sphere unscaled). segments, rings: the finest level
// (rings 0xFFFFFFFF: segments / 2), at least 6 x 4; each coarser `level` halves them (again at
// least 6 x 4).
[Kernel("mesh_sphere")]
void mesh_sphere(float radius, uint segments, uint rings, uint level, Flat<MeshVertex> vertices, Flat<uint> indices)
{
    uint s = max(segments, 6u);
    uint r = max(rings == MESH_NONE ? s / 2u : rings, 4u);
    for (uint l = 0u; l < level; ++l)
    {
        s = max(s / 2u, 6u);
        r = max(r / 2u, 4u);
    }
    for (uint i = 0u; i <= r; ++i)
    {
        float th = MESH_PI * float(i) / float(r);
        for (uint j = 0u; j <= s; ++j)
        {
            float ph = 2.0 * MESH_PI * float(j) / float(s);
            float3 n = float3(sin(th) * cos(ph), cos(th), sin(th) * sin(ph));
            mesh_vertex(vertices, n, n);
        }
    }
    uint w = s + 1u;
    for (uint i = 0u; i < r; ++i)
    {
        for (uint j = 0u; j < s; ++j)
        {
            uint a = i * w + j, b = i * w + j + 1u, c = (i + 1u) * w + j + 1u, d = (i + 1u) * w + j;
            if (i != 0u)
                mesh_tri(indices, a, b, d);
            if (i != r - 1u)
                mesh_tri(indices, b, c, d);
        }
    }
    mesh_fix_winding(vertices, indices, 0u);
    if (radius >= 0.0)
        mesh_scale(vertices, 0u, float3(radius));
}

// A capsule along y: hemispheres of `radius` at +-half_height joined by a cylinder. `rings`
// counts the rings of the full sphere (even); 0: from the segments (at least 6), as generated
// meshes use it.
[Kernel("mesh_capsule")]
void mesh_capsule(float radius, float half_height, uint segments, uint rings, Flat<MeshVertex> vertices, Flat<uint> indices)
{
    uint s = segments;
    if (rings == 0u)
    {
        s = max(segments, 6u);
        rings = max(s / 2u, 4u);
        rings += rings & 1u;
    }
    uint half = rings / 2u;
    // rows: the top hemisphere down to its equator, then the bottom one from its equator
    uint nrows = (half + 1u) + (rings - half + 1u);
    for (uint row = 0u; row < nrows; ++row)
    {
        uint ri = row <= half ? row : row - 1u;
        float th = MESH_PI * float(ri) / float(rings);
        float dy = row <= half ? half_height : -half_height;
        for (uint j = 0u; j <= s; ++j)
        {
            float ph = 2.0 * MESH_PI * float(j) / float(s);
            float3 n = float3(sin(th) * cos(ph), cos(th), sin(th) * sin(ph));
            mesh_vertex(vertices, float3(radius * n.x, radius * n.y + dy, radius * n.z), n);
        }
    }
    uint w = s + 1u;
    for (uint i = 0u; i + 1u < nrows; ++i)
    {
        for (uint j = 0u; j < s; ++j)
        {
            uint a = i * w + j, b = i * w + j + 1u, c = (i + 1u) * w + j + 1u, d = (i + 1u) * w + j;
            if (i != 0u)
                mesh_tri(indices, a, b, d);
            if (i != nrows - 2u)
                mesh_tri(indices, b, c, d);
        }
    }
    mesh_fix_winding(vertices, indices, 0u);
}

// A plane of `size` (x, z) facing +Y, n x n cells; size.x < 0: side 1 unscaled.
[Kernel("mesh_plane")]
void mesh_plane(uint n, float2 size, Flat<MeshVertex> vertices, Flat<uint> indices)
{
    for (uint z = 0u; z <= n; ++z)
        for (uint x = 0u; x <= n; ++x)
            mesh_vertex(vertices, float3(float(x) / float(n) - 0.5, 0.0, float(z) / float(n) - 0.5), float3(0.0, 1.0, 0.0));
    uint w = n + 1u;
    for (uint z = 0u; z < n; ++z)
    {
        for (uint x = 0u; x < n; ++x)
        {
            uint a = z * w + x, b = z * w + x + 1u, c = (z + 1u) * w + x + 1u, d = (z + 1u) * w + x;
            mesh_tri(indices, a, b, c);
            mesh_tri(indices, a, c, d);
        }
    }
    mesh_fix_winding(vertices, indices, 0u);
    if (size.x >= 0.0)
        mesh_scale(vertices, 0u, float3(size.x, 1.0, size.y));
}

// A flat-shaded convex mesh from triangles over `points` (counter-clockwise seen from outside),
// e.g. a physics hull.
[Kernel("mesh_convex")]
void mesh_convex(In<float3> points, In<uint3> triangles, Flat<MeshVertex> vertices, Flat<uint> indices)
{
    for (uint t = 0u; t < triangles.count(); ++t)
    {
        uint3 tr = triangles[t];
        float3 a = points[tr.x], b = points[tr.y], c = points[tr.z];
        float3 u = b - a, v = c - a;
        float3 n = float3(u.y * v.z - u.z * v.y, u.z * v.x - u.x * v.z, u.x * v.y - u.y * v.x);
        float l = max(sqrt(n.x * n.x + n.y * n.y + n.z * n.z), 1e-12);
        float3 normal = n / l;
        uint base = vertices.count();
        mesh_vertex(vertices, a, normal);
        mesh_vertex(vertices, b, normal);
        mesh_vertex(vertices, c, normal);
        mesh_tri(indices, base, base + 1u, base + 2u);
    }
}

// A box of half extents `half` with edges rounded by `radius` (`segments` per quarter).
// `axis`: scratch for the grid positions along one axis.
[Kernel("mesh_rounded_box")]
void mesh_rounded_box(float3 size, float radius, uint segments, Flat<MeshVertex> vertices, Flat<uint> indices, Flat<float> axu,
                      Flat<float> axv)
{
    float3 half = size * 0.5;
    float r = max(min(min(min(radius, half.x), half.y), half.z), 0.0);
    uint s = max(segments, 1u);
    if (!axu.reserve(2u * s + 2u) || !axv.reserve(2u * s + 2u))
        return;
    float sx[6] = { 1.0, -1.0, 1.0, -1.0, 1.0, -1.0 };
    for (uint f = 0u; f < 6u; ++f)
    {
        uint ax = f / 2u;
        float sign = sx[f];
        uint u = (ax + 1u) % 3u, v = (ax + 2u) % 3u;
        mesh_axis(axu, half[u], r, s);
        mesh_axis(axv, half[v], r, s);
        uint base = vertices.count();
        for (uint bj = 0u; bj < axv.count(); ++bj)
        {
            for (uint ai = 0u; ai < axu.count(); ++ai)
            {
                float3 p = float3(0.0);
                p[ax] = sign * half[ax];
                p[u] = axu[ai];
                p[v] = axv[bj];
                float3 inner = float3(clamp(p.x, -(half.x - r), half.x - r), clamp(p.y, -(half.y - r), half.y - r), clamp(p.z, -(half.z - r), half.z - r));
                float3 d = p - inner;
                float3 n;
                if (mesh_dot(d, d) > 1e-12)
                {
                    n = mesh_norm(d);
                }
                else
                {
                    n = float3(0.0);
                    n[ax] = sign;
                }
                float3 pos = r > 0.0 ? inner + n * r : p;
                mesh_vertex(vertices, pos, n);
            }
        }
        uint w = axu.count();
        float3 face_n = float3(0.0);
        face_n[ax] = sign;
        for (uint j = 0u; j + 1u < axv.count(); ++j)
        {
            for (uint i = 0u; i + 1u < w; ++i)
            {
                uint a = base + j * w + i, b = base + j * w + i + 1u, c = base + (j + 1u) * w + i + 1u, d = base + (j + 1u) * w + i;
                mesh_oriented(vertices, indices, a, b, c, face_n);
                mesh_oriented(vertices, indices, a, c, d, face_n);
            }
        }
    }
}

// Grid positions along one axis of a rounded box: the rounded band at each end, one span between
// (nearly equal neighbors merged).
void mesh_axis(Flat<float> out, float h, float r, uint s)
{
    out.clear();
    for (uint k = 0u; k <= s; ++k)
        mesh_axis_push(out, -h + r * float(k) / float(s));
    for (uint k = 0u; k <= s; ++k)
        mesh_axis_push(out, h - r + r * float(k) / float(s));
}
void mesh_axis_push(Flat<float> out, float x)
{
    if (out.count() > 0u && abs(x - out[out.count() - 1u]) < 1e-7)
        return;
    out.push(x);
}

// A profile (radius, height) revolved about Y: faceted along the profile, smooth around.
[Kernel("mesh_lathe")]
void mesh_lathe(uint segments, In<float2> profile, Flat<MeshVertex> vertices, Flat<uint> indices)
{
    uint seg = max(segments, 3u);
    for (uint k = 0u; k + 1u < profile.count(); ++k)
    {
        float2 a = profile[k], b = profile[k + 1u];
        float dr = b.x - a.x, dy = b.y - a.y;
        if (abs(dr) + abs(dy) < 1e-9)
            continue;
        // the outward normal in the profile plane (dy, -dr), when the profile runs upward
        uint base = vertices.count();
        for (uint s = 0u; s <= seg; ++s)
        {
            float ang = MESH_TAU * float(s) / float(seg);
            float c = cos(ang), sn = sin(ang);
            float3 n = mesh_norm(float3(dy * c, -dr, dy * sn));
            mesh_vertex(vertices, float3(a.x * c, a.y, a.x * sn), n);
            mesh_vertex(vertices, float3(b.x * c, b.y, b.x * sn), n);
        }
        for (uint s = 0u; s < seg; ++s)
        {
            uint a0 = base + 2u * s, b0 = base + 2u * s + 1u, a1 = base + 2u * s + 2u, b1 = base + 2u * s + 3u;
            float3 n = vertices[a0].normal;
            uint3 ts[2] = { uint3(a0, a1, b1), uint3(a0, b1, b0) };
            for (uint t = 0u; t < 2u; ++t)
            {
                float3 p = vertices[ts[t].x].pos, q = vertices[ts[t].y].pos, rr = vertices[ts[t].z].pos;
                float3 g = mesh_cross(q - p, rr - p);
                if (mesh_dot(g, g) < 1e-14)
                    continue; // collapsed at the axis
                mesh_oriented(vertices, indices, ts[t].x, ts[t].y, ts[t].z, n);
            }
        }
    }
}

// ---- outlines and polygons --------------------------------------------------------------------
public static const uint OUTLINE_STAR = 0u;    // a: points, outer, inner, twist
public static const uint OUTLINE_POLYGON = 1u; // a: sides, radius
public static const uint OUTLINE_CIRCLE = 2u;  // a: radius, segments
public static const uint OUTLINE_RRECT = 3u;   // a: size x, size y, radius, segments

public struct OutlineGen
{
    uint kind;
    uint n;   // points, sides or segments
    float4 a; // star: outer, inner, twist; polygon / circle: radius; rounded rectangle: w, h, radius
};

// The points of an outline shape (counter-clockwise, y up).
[Kernel("mesh_outline")]
void mesh_outline(OutlineGen g, Out<float2> points)
{
    if (g.kind == OUTLINE_STAR)
    {
        for (uint k = 0u; k < 2u * g.n; ++k)
        {
            float r = k % 2u == 0u ? g.a.x : g.a.y;
            float an = MESH_PI * float(k) / float(g.n) + (k % 2u == 0u ? 0.0 : g.a.z);
            points.push(float2(r * sin(an), r * cos(an)));
        }
    }
    else if (g.kind == OUTLINE_POLYGON)
    {
        for (uint k = 0u; k < g.n; ++k)
        {
            float an = MESH_TAU * float(k) / float(g.n);
            points.push(float2(g.a.x * sin(an), g.a.x * cos(an)));
        }
    }
    else if (g.kind == OUTLINE_CIRCLE)
    {
        for (uint k = 0u; k < g.n; ++k)
        {
            float an = MESH_TAU * float(k) / float(g.n);
            points.push(float2(g.a.x * cos(an), g.a.x * sin(an)));
        }
    }
    else
    {
        float hx = g.a.x * 0.5, hy = g.a.y * 0.5;
        float r = max(min(min(g.a.z, hx), hy), 0.0);
        float2 cs[4] = { float2(hx - r, hy - r), float2(-hx + r, hy - r), float2(-hx + r, -hy + r), float2(hx - r, -hy + r) };
        for (uint k = 0u; k < 4u; ++k)
        {
            for (uint s = 0u; s <= g.n; ++s)
            {
                float an = MESH_PI * 0.5 * (float(k) + float(s) / float(max(g.n, 1u)));
                float2 p = float2(cs[k].x + r * cos(an), cs[k].y + r * sin(an));
                if (points.count() > 0u && all(points[points.count() - 1u] == p))
                    continue;
                points.push(p);
            }
        }
    }
}

float2 mesh_dir(float2 a, float2 b)
{
    float dx = b.x - a.x, dy = b.y - a.y;
    float l = max(sqrt(dx * dx + dy * dy), 1e-12);
    return float2(dx / l, dy / l);
}

// The mitered offset of point i of a strip of half width h.
float2 mesh_ribbon_offset(In<float2> pts, uint i, float h, bool closed)
{
    uint n = pts.count();
    bool hp = i > 0u || closed, hn = i + 1u < n || closed;
    float2 prev = i > 0u ? mesh_dir(pts[i - 1u], pts[i]) : mesh_dir(pts[n - 1u], pts[0]);
    float2 next = i + 1u < n ? mesh_dir(pts[i], pts[i + 1u]) : mesh_dir(pts[n - 1u], pts[0]);
    float2 t;
    if (hp && hn)
    {
        float2 s = float2(prev.x + next.x, prev.y + next.y);
        float l = sqrt(s.x * s.x + s.y * s.y);
        t = l < 1e-6 ? prev : float2(s.x / l, s.y / l);
    }
    else if (hp)
        t = prev;
    else if (hn)
        t = next;
    else
        t = float2(1.0, 0.0);
    // the miter: the left normal, lengthened so the strip keeps its width
    float2 nrm = float2(-t.y, t.x);
    float k = hp && hn ? max(abs(nrm.x * -prev.y + nrm.y * prev.x), 0.25) : 1.0;
    return float2(nrm.x * h / k, nrm.y * h / k);
}

// The outline of a strip of `width` along a polyline (mitered): one polygon, or two (left and
// right rings) when closed.
[Kernel("mesh_ribbon")]
void mesh_ribbon(float width, uint closed, In<float2> points, Out<float2> polys, Out<uint> ends)
{
    uint n = points.count();
    if (n < 2u)
        return;
    float h = width * 0.5;
    bool c = closed != 0u;
    if (c)
    {
        for (uint i = 0u; i < n; ++i)
            polys.push(points[i] + mesh_ribbon_offset(points, i, h, c));
        ends.push(polys.count());
        for (uint i = 0u; i < n; ++i)
            polys.push(points[i] - mesh_ribbon_offset(points, i, h, c));
        ends.push(polys.count());
    }
    else
    {
        for (uint i = 0u; i < n; ++i)
            polys.push(points[i] - mesh_ribbon_offset(points, i, h, c));
        for (uint i = n; i > 0u; --i)
            polys.push(points[i - 1u] + mesh_ribbon_offset(points, i - 1u, h, c));
        ends.push(polys.count());
    }
}

float mesh_cross2(float2 o, float2 a, float2 b) { return (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x); }
bool mesh_in_triangle(float2 p, float2 a, float2 b, float2 c)
{
    return mesh_cross2(a, b, p) >= 0.0 && mesh_cross2(b, c, p) >= 0.0 && mesh_cross2(c, a, p) >= 0.0;
}

// A polygon of a point list: points [first, end).
struct Poly
{
    uint first;
    uint end;
    uint count() { return end - first; }
};

// Room for the polygon work over `np` points in `n` polygons: every list is bounded by the points
// plus two per hole (bridges). Asks for all of it before answering, so one restart makes room.
bool mesh_room(uint np, uint n, Flat<float2> pp, Flat<uint> pends, Flat<float2> points, Flat<uint3> tris, Flat<uint> depth, Flat<uint> holes,
               Flat<float2> outer, Flat<float2> tmp, Flat<uint> idx)
{
    uint m = np + 2u * n + 4u;
    bool room = pp.reserve(np);
    room = pends.reserve(n) && room;
    room = points.reserve(m) && room;
    room = tris.reserve(m) && room;
    room = depth.reserve(n) && room;
    room = holes.reserve(n) && room;
    room = outer.reserve(m) && room;
    room = tmp.reserve(m) && room;
    room = idx.reserve(m) && room;
    return room;
}

float mesh_area(Flat<float2> p, Poly q)
{
    float s = 0.0;
    uint n = q.count();
    for (uint i = 0u; i < n; ++i)
    {
        float2 a = p[q.first + i], b = p[q.first + (i + 1u) % n];
        s += a.x * b.y - b.x * a.y;
    }
    return s * 0.5;
}

bool mesh_point_in(float2 pt, Flat<float2> p, Poly q)
{
    bool inside = false;
    uint n = q.count();
    uint j = n - 1u;
    for (uint i = 0u; i < n; ++i)
    {
        float2 a = p[q.first + i], b = p[q.first + j];
        if ((a.y > pt.y) != (b.y > pt.y) && pt.x < (b.x - a.x) * (pt.y - a.y) / (b.y - a.y) + a.x)
            inside = !inside;
        j = i;
    }
    return inside;
}

void mesh_reverse(Flat<float2> p, Poly q)
{
    uint n = q.count();
    for (uint i = 0u; i < n / 2u; ++i)
    {
        float2 x = p[q.first + i];
        p[q.first + i] = p[q.first + n - 1u - i];
        p[q.first + n - 1u - i] = x;
    }
}

// Copies the polygons of `src` / `ends` that are usable (3 points or more, non-zero area) into
// `dst` / `dends`, points moved to ((x + shift) * scale, y * scale) when `move`; with `orient`,
// outlines counter-clockwise and holes clockwise by nesting. False: not yet room.
bool mesh_polys(In<float2> src, In<uint> ends, Flat<float2> dst, Flat<uint> dends, bool orient, bool move, float shift, float scale)
{
    dst.clear();
    dends.clear();
    uint first = 0u;
    for (uint k = 0u; k < ends.count(); ++k)
    {
        uint end = min(ends[k], src.count());
        uint start = dst.count();
        for (uint i = first; i < end; ++i)
            dst.push(move ? float2((src[i].x + shift) * scale, src[i].y * scale) : src[i]);
        first = end;
        Poly q = { start, dst.count() };
        if (!dst.ok())
            return false;
        if (q.count() < 3u || abs(mesh_area(dst, q)) <= 1e-12)
        {
            dst.resize(start);
            continue;
        }
        dends.push(dst.count());
    }
    if (!dends.ok())
        return false;
    if (!orient)
        return true;
    uint np = dends.count();
    for (uint i = 0u; i < np; ++i)
    {
        Poly p = { i == 0u ? 0u : dends[i - 1u], dends[i] };
        uint depth = 0u;
        for (uint j = 0u; j < np; ++j)
        {
            Poly q = { j == 0u ? 0u : dends[j - 1u], dends[j] };
            if (j != i && mesh_point_in(dst[p.first], dst, q))
                depth += 1u;
        }
        if ((mesh_area(dst, p) > 0.0) != (depth % 2u == 0u))
            mesh_reverse(dst, p);
    }
    return true;
}

// Merges hole `hole` (in `pts`, clockwise) into the outer polygon `outer` (counter-clockwise),
// through a bridge from the hole's rightmost vertex to a visible outer vertex (Eberly).
void mesh_bridge(Flat<float2> outer, Flat<float2> pts, Poly hole, Flat<float2> tmp)
{
    uint hn = hole.count();
    uint m = 0u;
    for (uint k = 1u; k < hn; ++k)
        if (pts[hole.first + k].x >= pts[hole.first + m].x)
            m = k;
    float2 mp = pts[hole.first + m];
    // the nearest edge the ray from mp to +x hits
    uint n = outer.count();
    bool found = false;
    float bx = 0.0;
    uint bi = 0u;
    for (uint i = 0u; i < n; ++i)
    {
        float2 a = outer[i], b = outer[(i + 1u) % n];
        if ((a.y > mp.y) != (b.y > mp.y) || a.y == mp.y || b.y == mp.y)
        {
            if (a.y == b.y)
                continue;
            float t = (mp.y - a.y) / (b.y - a.y);
            if (!(t >= 0.0 && t <= 1.0))
                continue;
            float x = a.x + t * (b.x - a.x);
            if (x >= mp.x && (!found || x < bx))
            {
                found = true;
                bx = x;
                bi = i;
            }
        }
    }
    uint p;
    if (found)
    {
        uint ia = bi, ib = (bi + 1u) % n;
        float2 ip = float2(bx, mp.y);
        p = outer[ia].x > outer[ib].x ? ia : ib;
        // a reflex vertex inside the triangle (mp, ip, p) blocks the view: take the one closest
        // in angle to the ray
        float2 t0 = mp, t1, t2;
        if (mesh_cross2(mp, ip, outer[p]) >= 0.0)
        {
            t1 = ip;
            t2 = outer[p];
        }
        else
        {
            t1 = outer[p];
            t2 = ip;
        }
        float best = MESH_FLT_MAX;
        for (uint k = 0u; k < n; ++k)
        {
            if (k == p)
                continue;
            float2 q = outer[k];
            float2 prev = outer[(k + n - 1u) % n], next = outer[(k + 1u) % n];
            bool reflex = mesh_cross2(prev, q, next) <= 0.0;
            if (reflex && mesh_in_triangle(q, t0, t1, t2))
            {
                float an = atan2(abs(q.y - mp.y), q.x - mp.x);
                if (an < best)
                {
                    best = an;
                    p = k;
                }
            }
        }
    }
    else
    {
        // no edge to the right (degenerate input): the nearest vertex
        p = 0u;
        for (uint k = 1u; k < n; ++k)
        {
            float2 d = outer[k] - mp, e = outer[p] - mp;
            if (d.x * d.x + d.y * d.y < e.x * e.x + e.y * e.y)
                p = k;
        }
    }
    tmp.clear();
    for (uint i = 0u; i <= p; ++i)
        tmp.push(outer[i]);
    for (uint k = 0u; k <= hn; ++k)
        tmp.push(pts[hole.first + (m + k) % hn]);
    for (uint i = p; i < n; ++i)
        tmp.push(outer[i]);
    outer.clear();
    for (uint i = 0u; i < tmp.count(); ++i)
        outer.push(tmp[i]);
}

// Ear clipping of the simple counter-clockwise polygon `poly` (bridged holes allowed); triangles
// with indices offset by `base`.
void mesh_ear_clip(Flat<float2> poly, Flat<uint3> tris, uint base, Flat<uint> idx)
{
    uint np = poly.count();
    if (!idx.resize(np))
        return;
    for (uint i = 0u; i < np; ++i)
        idx[i] = i;
    uint n = np;
    uint guard = 0u;
    while (n > 3u && guard < 4u * np * np + 16u)
    {
        guard += 1u;
        bool clipped = false;
        for (uint i = 0u; i < n; ++i)
        {
            uint ia = idx[(i + n - 1u) % n], ib = idx[i], ic = idx[(i + 1u) % n];
            float2 a = poly[ia], b = poly[ib], c = poly[ic];
            if (mesh_cross2(a, b, c) <= 1e-12)
                continue;
            bool blocked = false;
            for (uint j = 0u; j < n && !blocked; ++j)
            {
                uint k = idx[j];
                float2 q = poly[k];
                blocked = k != ia && k != ib && k != ic && any(q != a) && any(q != b) && any(q != c) && mesh_in_triangle(q, a, b, c);
            }
            if (!blocked)
            {
                tris.push(uint3(ia, ib, ic) + base);
                idx.remove(i);
                n -= 1u;
                clipped = true;
                break;
            }
        }
        if (!clipped)
        {
            // degenerate remainder (collinear or self-touching): drop the flattest vertex
            uint k = 0u;
            float ka = MESH_FLT_MAX;
            for (uint i = 0u; i < n; ++i)
            {
                float ar = abs(mesh_cross2(poly[idx[(i + n - 1u) % n]], poly[idx[i]], poly[idx[(i + 1u) % n]]));
                if (ar < ka)
                {
                    ka = ar;
                    k = i;
                }
            }
            idx.remove(k);
            n -= 1u;
        }
    }
    idx.resize(n);
    if (n == 3u && mesh_cross2(poly[idx[0]], poly[idx[1]], poly[idx[2]]) > 0.0)
        tris.push(uint3(idx[0], idx[1], idx[2]) + base);
}

float mesh_max_x(Flat<float2> p, Poly q)
{
    float m = -MESH_FLT_MAX;
    for (uint i = q.first; i < q.end; ++i)
        m = max(m, p[i].x);
    return m;
}

// Triangulates the usable polygons of `pp` / `ends` (outlines and holes by nesting: even depth
// outline, odd hole, whatever their winding) into `points` and counter-clockwise `tris`. The
// rest is working memory. False: not yet room.
bool mesh_triangulate_polys(Flat<float2> pp, Flat<uint> ends, Flat<float2> points, Flat<uint3> tris, Flat<uint> depth, Flat<uint> holes,
                            Flat<float2> outer, Flat<float2> tmp, Flat<uint> idx)
{
    uint np = ends.count();
    if (!depth.resize(np) || !holes.reserve(np))
        return false;
    for (uint i = 0u; i < np; ++i)
    {
        Poly p = { i == 0u ? 0u : ends[i - 1u], ends[i] };
        uint d = 0u;
        for (uint j = 0u; j < np; ++j)
        {
            Poly q = { j == 0u ? 0u : ends[j - 1u], ends[j] };
            if (j != i && mesh_point_in(pp[p.first], pp, q))
                d += 1u;
        }
        depth[i] = d;
    }
    for (uint i = 0u; i < np; ++i)
    {
        if (depth[i] % 2u == 1u)
            continue;
        Poly p = { i == 0u ? 0u : ends[i - 1u], ends[i] };
        outer.clear();
        for (uint k = p.first; k < p.end; ++k)
            outer.push(pp[k]);
        Poly o = { 0u, outer.count() };
        if (mesh_area(outer, o) < 0.0)
            mesh_reverse(outer, o);
        // holes directly inside this outline, rightmost first (a stable sort)
        holes.clear();
        for (uint j = 0u; j < np; ++j)
        {
            Poly h = { j == 0u ? 0u : ends[j - 1u], ends[j] };
            if (depth[j] == depth[i] + 1u && mesh_point_in(pp[h.first], pp, p))
            {
                if (mesh_area(pp, h) > 0.0)
                    mesh_reverse(pp, h);
                uint at = holes.count();
                holes.push(j);
                float mx = mesh_max_x(pp, h);
                while (at > 0u)
                {
                    uint prev = holes[at - 1u];
                    Poly ph = { prev == 0u ? 0u : ends[prev - 1u], ends[prev] };
                    if (!(mesh_max_x(pp, ph) < mx))
                        break;
                    holes[at] = prev;
                    at -= 1u;
                }
                holes[at] = j;
            }
        }
        for (uint k = 0u; k < holes.count(); ++k)
        {
            uint j = holes[k];
            Poly h = { j == 0u ? 0u : ends[j - 1u], ends[j] };
            mesh_bridge(outer, pp, h, tmp);
            if (!outer.ok() || !tmp.ok())
                return false;
        }
        mesh_ear_clip(outer, tris, points.count(), idx);
        for (uint k = 0u; k < outer.count(); ++k)
            points.push(outer[k]);
        if (!tris.ok() || !points.ok() || !idx.ok())
            return false;
    }
    return true;
}

// Polygons (outlines and holes by nesting) to counter-clockwise triangles over `points`.
[Kernel("mesh_triangulate")]
void mesh_triangulate(In<float2> polys, In<uint> ends, Flat<float2> points, Flat<uint3> triangles, Flat<float2> pp, Flat<uint> pends,
                      Flat<uint> depth, Flat<uint> holes, Flat<float2> outer, Flat<float2> tmp, Flat<uint> idx)
{
    if (!mesh_room(polys.count(), ends.count(), pp, pends, points, triangles, depth, holes, outer, tmp, idx))
        return;
    if (!mesh_polys(polys, ends, pp, pends, false, false, 0.0, 1.0))
        return;
    mesh_triangulate_polys(pp, pends, points, triangles, depth, holes, outer, tmp, idx);
}

public static const uint EXTRUDE_XZ = 0u; // outline (u, v) with v = +Z, height along Y
public static const uint EXTRUDE_XY = 1u; // standing in the XY plane, depth along Z

public struct ExtrudeGen
{
    float height;
    uint flat;     // flat side normals (else smoothed across vertices)
    uint axes;     // EXTRUDE_XZ or EXTRUDE_XY
    uint align;    // text: 0 left, 1 center, 2 right of `advance`
    float advance; // text: the pen advance (em)
    float scale;   // text: points scaled after the alignment shift; 0: points as given
};

float3 mesh_to3(ExtrudeGen g, float u, float v, float w) { return g.axes == EXTRUDE_XY ? float3(u, v, w) : float3(u, w, v); }

// A prism over polygons (outlines and holes) in a plane: caps at w = +-height / 2 (one cap at
// w = 0 for height 0) and sides.
[Kernel("mesh_extrude")]
void mesh_extrude(ExtrudeGen g, In<float2> polys, In<uint> ends, Flat<MeshVertex> vertices, Flat<uint> indices, Flat<float2> pp,
                  Flat<uint> pends, Flat<float2> points, Flat<uint3> tris, Flat<uint> depth, Flat<uint> holes,
                  Flat<float2> outer, Flat<float2> tmp, Flat<uint> idx)
{
    if (!mesh_room(polys.count(), ends.count(), pp, pends, points, tris, depth, holes, outer, tmp, idx))
        return;
    // text: aligned and scaled first; outlines counter-clockwise, holes clockwise (by nesting):
    // the material is on the left
    float shift = g.align == 1u ? -0.5 * g.advance : g.align == 2u ? -g.advance : 0.0;
    if (!mesh_polys(polys, ends, pp, pends, true, g.scale != 0.0, shift, g.scale))
        return;
    if (!mesh_triangulate_polys(pp, pends, points, tris, depth, holes, outer, tmp, idx))
        return;
    float h = g.height;
    float3 up = mesh_norm(mesh_to3(g, 0.0, 0.0, 1.0) - mesh_to3(g, 0.0, 0.0, 0.0));
    uint caps = h > 0.0 ? 2u : 1u;
    for (uint c = 0u; c < caps; ++c)
    {
        float w = h > 0.0 ? (c == 0u ? 0.5 : -0.5) : 0.0;
        float s = c == 0u ? 1.0 : -1.0;
        uint base = vertices.count();
        float3 n = up * s;
        for (uint i = 0u; i < points.count(); ++i)
            mesh_vertex(vertices, mesh_to3(g, points[i].x, points[i].y, w * h), n);
        for (uint t = 0u; t < tris.count(); ++t)
        {
            uint3 tr = tris[t] + base;
            mesh_oriented(vertices, indices, tr.x, tr.y, tr.z, n);
        }
    }
    if (h <= 0.0)
        return;
    float3 o = mesh_to3(g, 0.0, 0.0, 0.0);
    for (uint k = 0u; k < pends.count(); ++k)
    {
        Poly p = { k == 0u ? 0u : pends[k - 1u], pends[k] };
        uint n = p.count();
        for (uint i = 0u; i < n; ++i)
        {
            uint j = (i + 1u) % n;
            float3 en = mesh_edge_n(g, pp, p, i, o);
            float3 ni, nj;
            if (g.flat != 0u)
            {
                ni = en;
                nj = en;
            }
            else
            {
                ni = mesh_norm(mesh_edge_n(g, pp, p, (i + n - 1u) % n, o) + en);
                nj = mesh_norm(en + mesh_edge_n(g, pp, p, j, o));
            }
            uint base = vertices.count();
            float2 pi = pp[p.first + i], pj = pp[p.first + j];
            mesh_vertex(vertices, mesh_to3(g, pi.x, pi.y, 0.5 * h), ni);
            mesh_vertex(vertices, mesh_to3(g, pj.x, pj.y, 0.5 * h), nj);
            mesh_vertex(vertices, mesh_to3(g, pj.x, pj.y, -0.5 * h), nj);
            mesh_vertex(vertices, mesh_to3(g, pi.x, pi.y, -0.5 * h), ni);
            mesh_oriented(vertices, indices, base, base + 1u, base + 2u, en);
            mesh_oriented(vertices, indices, base, base + 2u, base + 3u, en);
        }
    }
}

// Away from the material: the right of edge i (dy, -dx), mapped to 3D.
float3 mesh_edge_n(ExtrudeGen g, Flat<float2> pp, Poly p, uint i, float3 o)
{
    uint n = p.count();
    float2 a = pp[p.first + i], b = pp[p.first + (i + 1u) % n];
    return mesh_norm(mesh_to3(g, b.y - a.y, a.x - b.x, 0.0) - o);
}

// ---- meshlets ---------------------------------------------------------------------------------
// Center and radius around the AABB center of `n` points.
float4 mesh_sphere_of<let N : int>(float3 pts[N], uint n)
{
    float3 lo = float3(MESH_FLT_MAX), hi = float3(-MESH_FLT_MAX);
    for (uint i = 0u; i < n; ++i)
    {
        lo = min(lo, pts[i]);
        hi = max(hi, pts[i]);
    }
    float3 c = float3((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, (lo.z + hi.z) * 0.5);
    float r = 0.0;
    for (uint i = 0u; i < n; ++i)
        r = max(r, mesh_dot(pts[i] - c, pts[i] - c));
    return float4(c, sqrt(r));
}

// Where meshlet_build is (resumable: it continues here after KERNEL_MORE).
struct MeshletState
{
    uint phase; // 0: start, 1: meshlets, 2: groups, 3: done
    uint t;     // the next triangle
    uint vn;    // the open meshlet's vertices and triangles
    uint tn;
    uint verts[MESHLET_VERTICES];
    uint3 tris[MESHLET_TRIANGLES];
};

// Greedy meshlets in index order. `local` (flat): per mesh vertex its index in the open meshlet.
// Resumable: a meshlet is written whole or not at all; when its outputs cannot take more chunks
// the kernel returns KERNEL_MORE and continues with the same triangle.
[Kernel("meshlet_build")]
uint meshlet_build(In<MeshVertex> vertices, In<uint> indices, Out<Meshlet> meshlets, Out<uint> meshlet_vertices, Out<uint> meshlet_triangles,
                   Out<MeshGroup> groups, Out<float4> sphere, Flat<uint> local, State<MeshletState> state)
{
    MeshletState st = state.get();
    uint nv = vertices.count();
    uint nt = indices.count() / 3u;
    if (st.phase == 0u)
    {
        if (!local.resize(nv) || !sphere.reserve(1u))
        {
            state.set(st);
            return KERNEL_MORE;
        }
        Flat<uint> L0 = local;
        float3 lo = float3(MESH_FLT_MAX), hi = float3(-MESH_FLT_MAX);
        for (uint i = 0u; i < nv; ++i)
        {
            L0[i] = MESH_NONE;
            lo = min(lo, vertices[i].pos);
            hi = max(hi, vertices[i].pos);
        }
        float3 mc = float3((lo.x + hi.x) * 0.5, (lo.y + hi.y) * 0.5, (lo.z + hi.z) * 0.5);
        float mr = 0.0;
        for (uint i = 0u; i < nv; ++i)
            mr = max(mr, mesh_dot(vertices[i].pos - mc, vertices[i].pos - mc));
        sphere.push(float4(mc, sqrt(mr)));
        st.phase = 1u;
    }
    if (st.phase == 1u)
    {
        // the vertex map flat (random access), the outputs through writers (block-wise appends)
        Flat<uint> L = local;
        Writer<Meshlet> wm = meshlets.writer();
        Writer<uint> wv = meshlet_vertices.writer();
        Writer<uint> wt = meshlet_triangles.writer();
        // the open meshlet in locals (registers and a small stack array), saved only on return
        uint vn = st.vn, tn = st.tn;
        uint verts[MESHLET_VERTICES];
        uint3 tris[MESHLET_TRIANGLES];
        for (uint i = 0u; i < vn; ++i)
            verts[i] = st.verts[i];
        for (uint i = 0u; i < tn; ++i)
            tris[i] = st.tris[i];
        for (uint t = st.t; t <= nt; ++t)
        {
            uint3 tr = t < nt ? uint3(indices[3u * t], indices[3u * t + 1u], indices[3u * t + 2u]) : uint3(0u);
            uint fresh = 0u;
            if (t < nt)
            {
                fresh += L[tr.x] == MESH_NONE ? 1u : 0u;
                fresh += L[tr.y] == MESH_NONE && tr.y != tr.x ? 1u : 0u;
                fresh += L[tr.z] == MESH_NONE && tr.z != tr.x && tr.z != tr.y ? 1u : 0u;
            }
            if ((t == nt || vn + fresh > MESHLET_VERTICES || tn + 1u > MESHLET_TRIANGLES) && tn > 0u)
            {
                // flush the open meshlet: all of its outputs fit, or nothing is written
                if (!wm.reserve(1u) || !wv.reserve(vn) || !wt.reserve(tn))
                {
                    wm.done();
                    wv.done();
                    wt.done();
                    st.t = t;
                    st.vn = vn;
                    st.tn = tn;
                    for (uint i = 0u; i < vn; ++i)
                        st.verts[i] = verts[i];
                    for (uint i = 0u; i < tn; ++i)
                        st.tris[i] = tris[i];
                    state.set(st);
                    return KERNEL_MORE;
                }
                // bounds, normal cone (average face normal, cutoff from the widest deviation)
                float3 pts[MESHLET_VERTICES];
                for (uint i = 0u; i < vn; ++i)
                    pts[i] = vertices[verts[i]].pos;
                float4 s = mesh_sphere_of(pts, vn);
                float3 axis = float3(0.0);
                for (uint i = 0u; i < tn; ++i)
                {
                    float3 a = pts[tris[i].x], b = pts[tris[i].y], c = pts[tris[i].z];
                    axis += mesh_norm0(mesh_cross(b - a, c - a));
                }
                axis = mesh_norm0(axis);
                float mindp = 1.0;
                for (uint i = 0u; i < tn; ++i)
                {
                    float3 a = pts[tris[i].x], b = pts[tris[i].y], c = pts[tris[i].z];
                    mindp = min(mindp, mesh_dot(mesh_norm0(mesh_cross(b - a, c - a)), axis));
                }
                Meshlet m;
                m.sphere = s;
                m.cone = mindp <= 0.0 || all(axis == float3(0.0)) ? float4(0.0, 0.0, 0.0, 1.0) : float4(axis, sqrt(1.0 - mindp * mindp));
                m.vertex_offset = wv.count();
                m.triangle_offset = wt.count();
                m.vertex_count = vn;
                m.triangle_count = tn;
                wm.push(m);
                for (uint i = 0u; i < vn; ++i)
                {
                    wv.push(verts[i]);
                    L[verts[i]] = MESH_NONE;
                }
                for (uint i = 0u; i < tn; ++i)
                    wt.push(tris[i].x | tris[i].y << 8 | tris[i].z << 16);
                vn = 0u;
                tn = 0u;
            }
            if (t == nt)
                break;
            uint3 lt;
            for (uint k = 0u; k < 3u; ++k)
            {
                uint v = tr[k];
                if (L[v] == MESH_NONE)
                {
                    L[v] = vn;
                    verts[vn] = v;
                    vn += 1u;
                }
                lt[k] = L[v];
            }
            tris[tn] = lt;
            tn += 1u;
        }
        wm.done();
        wv.done();
        wt.done();
        st.t = nt + 1u;
        st.vn = 0u;
        st.tn = 0u;
        st.phase = 2u;
    }
    if (st.phase == 2u)
    {
        // groups of consecutive meshlets (the greedy order keeps them local), bounded by a sphere
        // around their meshlets' spheres
        uint nm = meshlets.count();
        if (!groups.reserve((nm + MESH_GROUP_MESHLETS - 1u) / MESH_GROUP_MESHLETS))
        {
            state.set(st);
            return KERNEL_MORE;
        }
        View<Meshlet> M = meshlets.view();
        for (uint first = 0u; first < nm; first += MESH_GROUP_MESHLETS)
        {
            uint cnt = min(MESH_GROUP_MESHLETS, nm - first);
            float3 c[MESH_GROUP_MESHLETS];
            for (uint i = 0u; i < cnt; ++i)
                c[i] = M[first + i].sphere.xyz;
            float4 gs = mesh_sphere_of(c, cnt);
            float r = 0.0;
            for (uint i = 0u; i < cnt; ++i)
            {
                float4 s = M[first + i].sphere;
                r = max(r, sqrt(mesh_dot(s.xyz - gs.xyz, s.xyz - gs.xyz)) + s.w);
            }
            MeshGroup g;
            g.sphere = float4(gs.xyz, r);
            g.first = first;
            g.count = cnt;
            groups.push(g);
        }
        st.phase = 3u;
    }
    state.set(st);
    return 0u;
}
