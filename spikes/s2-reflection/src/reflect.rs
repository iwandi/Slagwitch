//! Turns slangc reflection JSON into a job description + binding plan (spec 03-glue §1, §4.1).
//! The binding plan holds only byte offsets taken from reflection. There are no Rust mirror structs.
use crate::json::Json;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Read,
    ReadWrite,
}

/// One fabric column bound to a view (`In<T,A>` / `InOut<T,A>`).
#[derive(Debug, Clone)]
pub struct ColumnBinding {
    pub field: String, // "Component.field"
    pub access: Access,
    pub elem_size: usize,
    pub data_off: usize,        // StructuredBuffer {T*, size_t}
    pub idx_off: Option<usize>, // Indexed: StructuredBuffer<uint> gather index
}

impl ColumnBinding {
    pub fn component(&self) -> &str {
        self.field.split('.').next().unwrap()
    }
}

#[derive(Debug, Clone)]
pub struct UniformBinding {
    pub name: String,
    pub off: usize,
    pub size: usize,
    pub fields: Vec<(String, usize)>, // struct uniforms: field name -> absolute offset
}

#[derive(Debug, Clone)]
pub struct BatchBinding {
    pub count_off: usize,
    pub id_start_off: usize,
    pub mask_off: Option<usize>, // Masked: StructuredBuffer<uint> presence bits
}

#[derive(Debug, Clone)]
pub struct JobInfo {
    pub entry: String,
    pub name: String,
    pub phase: String,
    pub with: Vec<String>,
    pub without: Vec<String>,
    pub after: Vec<String>,
    pub batch_bytes: Option<usize>,
    pub group_size: u32,
    pub batch: BatchBinding,
    pub columns: Vec<ColumnBinding>,
    pub uniforms: Vec<UniformBinding>,
    pub params_size: usize,
}

impl JobInfo {
    /// Strategy-independent access set: sorted (field, access).
    pub fn access_set(&self) -> Vec<(String, Access)> {
        let mut v: Vec<_> = self.columns.iter().map(|c| (c.field.clone(), c.access)).collect();
        v.sort();
        v
    }
    /// All components a slot must have: those behind bound columns plus `With`.
    pub fn required_components(&self) -> Vec<String> {
        let mut v: Vec<String> = self.columns.iter().map(|c| c.component().to_string()).collect();
        v.extend(self.with.iter().cloned());
        v.sort();
        v.dedup();
        v
    }
    pub fn bytes_per_slot(&self) -> usize {
        self.columns.iter().map(|c| c.elem_size * if c.access == Access::ReadWrite { 2 } else { 1 }).sum()
    }
}

type R<T> = Result<T, String>;

fn off(j: &Json) -> R<usize> {
    j.at(&["binding", "offset"]).and_then(Json::num).map(|n| n as usize).ok_or("missing binding.offset".into())
}
fn size(j: &Json) -> R<usize> {
    j.at(&["binding", "size"]).and_then(Json::num).map(|n| n as usize).ok_or("missing binding.size".into())
}
fn type_name(j: &Json) -> Option<&str> {
    j.at(&["type", "name"]).and_then(Json::str)
}
fn fields(j: &Json) -> &[Json] {
    j.at(&["type", "fields"]).map(Json::arr).unwrap_or(&[])
}
fn field<'a>(j: &'a Json, name: &str) -> Option<&'a Json> {
    fields(j).iter().find(|f| f.get("name").and_then(Json::str) == Some(name))
}

fn scalar_size(t: &str) -> R<usize> {
    Ok(match t {
        "int8" | "uint8" => 1,
        "int16" | "uint16" | "float16" => 2,
        "int32" | "uint32" | "float32" | "bool" => 4,
        "int64" | "uint64" | "float64" => 8,
        other => return Err(format!("unsupported scalar type {other}")),
    })
}

fn elem_size(t: &Json) -> R<usize> {
    match t.get("kind").and_then(Json::str) {
        Some("scalar") => scalar_size(t.get("scalarType").and_then(Json::str).unwrap_or("?")),
        Some("vector") => {
            let n = t.get("elementCount").and_then(Json::num).unwrap_or(0.0) as usize;
            Ok(n * elem_size(t.get("elementType").ok_or("vector without elementType")?)?)
        }
        k => Err(format!("unsupported column element kind {k:?}")),
    }
}

/// Collects user attributes as name -> argument strings.
fn attrs(j: &Json) -> Vec<(String, Vec<String>)> {
    j.get("userAttribs")
        .map(Json::arr)
        .unwrap_or(&[])
        .iter()
        .map(|a| {
            let name = a.get("name").and_then(Json::str).unwrap_or("").to_string();
            let args = a
                .get("arguments")
                .map(Json::arr)
                .unwrap_or(&[])
                .iter()
                .map(|x| match x {
                    Json::Str(s) => s.clone(),
                    Json::Num(n) => format!("{n}"),
                    other => format!("{other:?}"),
                })
                .collect();
            (name, args)
        })
        .collect()
}

fn attr<'a>(a: &'a [(String, Vec<String>)], name: &str) -> Option<&'a [String]> {
    a.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_slice())
}

fn list(a: &[(String, Vec<String>)], name: &str) -> Vec<String> {
    attr(a, name)
        .and_then(|v| v.first())
        .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect())
        .unwrap_or_default()
}

fn is_view(j: &Json) -> bool {
    matches!(type_name(j), Some("In") | Some("InOut"))
}

/// Parses an `In<T,A>` / `InOut<T,A>` view located at absolute offset `base`.
fn parse_view(v: &Json, base: usize, path: String) -> R<ColumnBinding> {
    let data = field(v, "data").ok_or_else(|| format!("{path}: view without `data`"))?;
    let ty = data.get("type").ok_or("data without type")?;
    let access = if ty.get("access").and_then(Json::str) == Some("readWrite") { Access::ReadWrite } else { Access::Read };
    let elem = elem_size(ty.get("resultType").ok_or("buffer without resultType")?)?;
    let idx_off = match field(v, "map") {
        Some(m) if type_name(m) == Some("IndexData") => {
            let idx = field(m, "idx").ok_or("IndexData without idx")?;
            Some(base + off(m)? + off(idx)?)
        }
        _ => None,
    };
    Ok(ColumnBinding { field: path, access, elem_size: elem, data_off: base + off(data)?, idx_off })
}

pub fn parse_entry(e: &Json) -> R<JobInfo> {
    let entry = e.get("name").and_then(Json::str).ok_or("entry without name")?.to_string();
    let a = attrs(e);
    let mut batch = None;
    let mut columns = Vec::new();
    let mut uniforms = Vec::new();
    let mut params_size = 0;

    for p in e.get("parameters").map(Json::arr).unwrap_or(&[]) {
        let pname = p.get("name").and_then(Json::str).unwrap_or("?").to_string();
        if p.get("binding").is_none() {
            continue; // varying input (SV_DispatchThreadID etc.)
        }
        let base = off(p)?;
        params_size = params_size.max(base + size(p)?);
        let pattrs = attrs(p);

        if type_name(p) == Some("Batch") {
            let count = field(p, "count").ok_or("Batch.count")?;
            let ids = field(p, "id_start").ok_or("Batch.id_start")?;
            let mask_off = match field(p, "seg") {
                Some(s) if type_name(s) == Some("MaskData") => {
                    Some(base + off(s)? + off(field(s, "bits").ok_or("MaskData.bits")?)?)
                }
                _ => None,
            };
            batch = Some(BatchBinding { count_off: base + off(count)?, id_start_off: base + off(ids)?, mask_off });
        } else if is_view(p) {
            // Field-level form: [Field("Component.field")] uniform In<T,A> x
            let path = attr(&pattrs, "Field")
                .and_then(|v| v.first())
                .ok_or_else(|| format!("{entry}.{pname}: view parameter needs [Field(\"Component.field\")]"))?;
            columns.push(parse_view(p, base, path.clone())?);
        } else if !fields(p).is_empty() && fields(p).iter().all(is_view) {
            // Component-level form: generated `<Component>_<Access><A>` bundling field views
            let tn = type_name(p).unwrap_or("");
            let comp = tn.rsplit_once('_').map(|(c, _)| c).ok_or_else(|| format!("bad component view name {tn}"))?;
            for f in fields(p) {
                let fname = f.get("name").and_then(Json::str).unwrap_or("?");
                columns.push(parse_view(f, base + off(f)?, format!("{comp}.{fname}"))?);
            }
        } else {
            let fields = fields(p)
                .iter()
                .map(|f| Ok((f.get("name").and_then(Json::str).unwrap_or("?").to_string(), base + off(f)?)))
                .collect::<R<Vec<_>>>()?;
            uniforms.push(UniformBinding { name: pname, off: base, size: size(p)?, fields });
        }
    }

    let tg = e.get("threadGroupSize").map(Json::arr).unwrap_or(&[]);
    Ok(JobInfo {
        name: attr(&a, "Job").and_then(|v| v.first()).cloned().unwrap_or_else(|| entry.clone()),
        entry,
        phase: attr(&a, "Phase").and_then(|v| v.first()).cloned().unwrap_or_else(|| "default".into()),
        with: list(&a, "With"),
        without: list(&a, "Without"),
        after: list(&a, "After"),
        batch_bytes: attr(&a, "BatchBytes").and_then(|v| v.first()).and_then(|s| s.parse::<f64>().ok()).map(|n| n as usize),
        group_size: tg.first().and_then(Json::num).unwrap_or(1.0) as u32,
        batch: batch.ok_or("job has no Batch<A> parameter")?,
        columns,
        uniforms,
        params_size: params_size.next_multiple_of(16),
    })
}

pub fn parse_module(j: &Json) -> R<Vec<JobInfo>> {
    j.get("entryPoints").map(Json::arr).unwrap_or(&[]).iter().map(parse_entry).collect()
}
