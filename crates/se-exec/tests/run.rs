//! M2: generated job entries running over real fabric blocks (Direct / Masked), single thread.
mod common;
use common::*;
use se_exec::Executor;
use se_exec::Frame;
use se_slang::{Access, BuildOptions, build_jobs};

#[test]
fn jobs_compile_bind_and_generate_schema_module() {
    let (_f, m) = build("compile");
    let names: Vec<&str> = m.jobs.iter().map(|j| j.name()).collect();
    assert_eq!(names, ["drag", "integrate", "age"]);
    let ig = m.job("integrate").unwrap();
    assert_eq!(ig.decl.access_set(), vec![("Transform.pos".to_string(), Access::ReadWrite), ("Velocity.linear".to_string(), Access::Read)]);
    let schema = std::fs::read_to_string(out_dir("compile").join("schema.slang")).unwrap();
    assert!(
        schema.contains("public struct Transform : IComponent\n{\n    public vector<float,3> pos;\n    public vector<float,4> rot;"),
        "{schema}"
    );
    assert!(!schema.contains("struct Alive"), "tag components get no struct");
    assert!(!schema.contains("core."), "core streams are not exposed");
    assert_eq!(m.entries.len(), 9, "3 jobs x 3 strategies");
    Executor::load(m).unwrap();
}

#[test]
fn integrate_direct_is_bit_exact_and_respects_filters() {
    let (mut f, mut ex) = setup("direct");
    let units = spawn(&mut f, "unit", 20_480); // whole id pages: a partly filled last page would run Masked
    let statues = spawn(&mut f, "statue", 3_000);
    let bullets = spawn(&mut f, "bullet", 2_000);
    let all: Vec<u32> = units.iter().chain(&statues).chain(&bullets).copied().collect();
    init_motion(&mut f, &all);
    let pos = f.field("Transform.pos").unwrap();
    let before: Vec<F3> = all.iter().map(|&id| f.read(id, pos).unwrap()).collect();

    let ig = ex.job_id("integrate").unwrap();
    let dt = 1.0f32 / 60.0;
    ex.set_uniform(ig, "frame.dt", dt).unwrap();
    let st = ex.run(ig, &mut f);
    assert_eq!(st.masked_batches, 0, "no holes: every batch is Direct ({st:?})");
    assert!(st.direct_batches > 0);

    let vel = f.field("Velocity.linear").unwrap();
    for (i, &id) in all.iter().enumerate() {
        let got: F3 = f.read(id, pos).unwrap();
        let moves = units.contains(&id); // statues are Frozen, bullets lack Alive
        let want = if moves {
            let v: F3 = f.read(id, vel).unwrap();
            [before[i][0] + v[0] * dt, before[i][1] + v[1] * dt, before[i][2] + v[2] * dt]
        } else {
            before[i]
        };
        assert_eq!(got, want, "id {id}");
    }
    f.validate().unwrap();
}

#[test]
fn holes_run_masked_batches() {
    let (mut f, mut ex) = setup("masked");
    let units = spawn(&mut f, "unit", 10_000);
    init_motion(&mut f, &units);
    for &id in units.iter().filter(|id| *id % 3 == 0) {
        f.despawn(f.handle(id)).unwrap();
    }
    let pos = f.field("Transform.pos").unwrap();
    let vel = f.field("Velocity.linear").unwrap();
    let before: Vec<Option<F3>> = units.iter().map(|&id| f.read(id, pos)).collect();
    let ig = ex.job_id("integrate").unwrap();
    ex.set_uniform(ig, "frame.dt", 0.5f32).unwrap();
    let st = ex.run(ig, &mut f);
    assert!(st.masked_batches > 0 && st.direct_batches == 0, "{st:?}");
    for (i, &id) in units.iter().enumerate() {
        if id % 3 == 0 {
            assert!(f.read::<F3>(id, pos).is_none());
            continue;
        }
        let (b, v): (F3, F3) = (before[i].unwrap(), f.read(id, vel).unwrap());
        assert_eq!(f.read::<F3>(id, pos).unwrap(), [b[0] + v[0] * 0.5, b[1] + v[1] * 0.5, b[2] + v[2] * 0.5], "id {id}");
    }
}

#[test]
fn component_params_uniforms_out_and_instance_id() {
    let (mut f, mut ex) = setup("drag_age");
    let units = spawn(&mut f, "unit", 5_000);
    let statues = spawn(&mut f, "statue", 700);
    let all: Vec<u32> = units.iter().chain(&statues).copied().collect();
    init_motion(&mut f, &all);
    let (vel, hp, ticks) = (f.field("Velocity.linear").unwrap(), f.field("Health.hp").unwrap(), f.field("Age.ticks").unwrap());
    for &id in &all {
        f.write(id, hp, 10.0 + (id % 90) as f32);
    }
    let v0: Vec<F3> = all.iter().map(|&id| f.read(id, vel).unwrap()).collect();

    let (drag, age) = (ex.job_id("drag").unwrap(), ex.job_id("age").unwrap());
    ex.set_uniform(drag, "k", 0.3f32).unwrap();
    ex.set_uniform(age, "frame", Frame { dt: 0.0, index: 7, step: 0, steps: 1, ..Default::default() }).unwrap();
    ex.run(drag, &mut f);
    let st = ex.run(age, &mut f);
    assert!(st.direct_batches > 0);

    for (i, &id) in all.iter().enumerate() {
        let s = 1.0 - 0.3 * (1.0 - (10.0 + (id % 90) as f32) / 100.0);
        assert_eq!(f.read::<F3>(id, vel).unwrap(), [v0[i][0] * s, v0[i][1] * s, v0[i][2] * s], "drag id {id}");
        assert_eq!(f.read::<u32>(id, ticks), Some(id * 3 + 7), "age id {id} (InstanceId = id_start + i)");
    }
}

#[test]
fn schema_mismatch_is_reported() {
    let (f, _) = build("mismatch_base");
    let dir = out_dir("mismatch");
    std::fs::create_dir_all(&dir).unwrap();
    let bad = dir.join("bad.slang");
    std::fs::write(
        &bad,
        "import fabric; import schema;\n[Job(\"bad\")]\nvoid bad([Field(\"Transform.pos\")] inout float2 p) { p += 1; }\n",
    )
    .unwrap();
    let opts = BuildOptions { out_dir: dir.join("out"), job_files: vec![bad], cpu_features: None };
    let e = build_jobs(&f.schema(), &opts).err().expect("type mismatch must fail");
    assert!(e.contains("\"Transform.pos\" is vector<float,3> in the schema, but the parameter is vector<float,2>"), "{e}");
}
