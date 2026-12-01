// Body setup as jobs (spec 14 §5, S3): a collider's bounding radius and a body's mass properties
// follow from its shape and density, so templates and hosts write only those. Bodies that are set
// up already (radius > 0; inverse mass > 0, density <= 0 or kinematic) are left alone; hulls (P3e)
// get their mass from the volume and inertia `hull_build` (hull.slang, spec 15 C2) gave them.
//   body_setup  collider_setup, mass_setup, hull_mass_setup
import fabric;
import schema;
import physics_lib;

static const float SETUP_PI = 3.14159265358979;


[Job("collider_setup")]
[Phase("body_setup")]
void collider_setup([Field("Collider.shape")] uint shape, [Field("Collider.extent")] float3 e, [Field("Collider.radius")] inout float radius)
{
    if (radius > 0.0)
        return;
    if (shape == 0u)
        radius = e.x;
    else if (shape == 1u)
        radius = length(e);
    else if (shape == 2u)
        radius = e.x + e.y;
}

// Mass and principal moments of inertia at the collider's density; the world inverse inertia
// from the body's rotation (finalize keeps it up to date afterwards).
[Job("mass_setup")]
[Phase("body_setup")]
[Without("Kinematic")]
void mass_setup([Field("Collider.shape")] uint shape, [Field("Collider.extent")] float3 e, [Field("Collider.density")] float density,
                [Field("Transform.rot")] float4 rot, [Field("Mass.inv_mass")] inout float inv_mass, [Field("Mass.inv_inertia")] inout float3 inv_i,
                [Field("Mass.inv_inertia_world")] inout float3x3 world)
{
    if (inv_mass > 0.0 || density <= 0.0 || shape > 2u)
        return;
    float m;
    float3 i;
    if (shape == 0u)
    {
        float r = e.x;
        m = density * 4.0 / 3.0 * SETUP_PI * r * r * r;
        i = float3(0.4 * m * r * r);
    }
    else if (shape == 1u)
    {
        m = density * 8.0 * e.x * e.y * e.z;
        i = float3(m / 3.0 * (e.y * e.y + e.z * e.z), m / 3.0 * (e.x * e.x + e.z * e.z), m / 3.0 * (e.x * e.x + e.y * e.y));
    }
    else
    {
        // a capsule: a cylinder of length 2h plus two hemispheres (a sphere), axis y
        float r = e.x;
        float l = 2.0 * e.y;
        float mc = density * SETUP_PI * r * r * l;
        float ms = density * 4.0 / 3.0 * SETUP_PI * r * r * r;
        float iy = mc * r * r / 2.0 + ms * 0.4 * r * r;
        float ix = mc * (l * l / 12.0 + r * r / 4.0) + ms * (0.4 * r * r + l * l / 4.0 + 3.0 * l * r / 8.0);
        m = mc + ms;
        i = float3(ix, iy, ix);
    }
    setup_mass(m, i, rot, inv_mass, inv_i, world);
}

// Inverse mass and inertia, and the world inverse inertia R diag(1 / i) R^T.
void setup_mass(float m, float3 i, float4 rot, out float inv_mass, out float3 inv_i, out float3x3 world)
{
    inv_mass = 1.0 / m;
    inv_i = 1.0 / i;
    float3 c0 = qrot(rot, float3(1.0, 0.0, 0.0));
    float3 c1 = qrot(rot, float3(0.0, 1.0, 0.0));
    float3 c2 = qrot(rot, float3(0.0, 0.0, 1.0));
    for (uint r = 0u; r < 3u; ++r)
        for (uint c = 0u; c < 3u; ++c)
            world[r][c] = inv_i.x * c0[r] * c0[c] + inv_i.y * c1[r] * c1[c] + inv_i.z * c2[r] * c2[c];
}

// Hulls: mass and principal moments from the hull's volume and inertia per unit density.
[Job("hull_mass_setup")]
[Phase("body_setup")]
[Without("Kinematic")]
[After("mass_setup")]
void hull_mass_setup([Field("Collider.shape")] uint shape, [Field("Collider.density")] float density, [Field("Hull.volume")] float volume,
                     [Field("Hull.inertia")] float3 inertia, [Field("Transform.rot")] float4 rot, [Field("Mass.inv_mass")] inout float inv_mass,
                     [Field("Mass.inv_inertia")] inout float3 inv_i, [Field("Mass.inv_inertia_world")] inout float3x3 world)
{
    if (inv_mass > 0.0 || density <= 0.0 || shape != 3u || volume <= 0.0)
        return;
    setup_mass(density * volume, density * inertia, rot, inv_mass, inv_i, world);
}
