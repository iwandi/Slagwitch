//! Minimal FFI to Slang's C compile + reflection API (slang.h / slang-deprecated.h),
//! linked against our self-built slang.dll. Used at load time only.
#![allow(non_camel_case_types, dead_code)]
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};

#[repr(C)]
pub struct SlangSession(c_void);
#[repr(C)]
pub struct SlangCompileRequest(c_void);
#[repr(C)]
pub struct SlangReflection(c_void);
#[repr(C)]
pub struct Func(c_void);
#[repr(C)]
pub struct Var(c_void);
#[repr(C)]
pub struct Type(c_void);
#[repr(C)]
pub struct Attr(c_void);
#[repr(C)]
pub struct Decl(c_void);
#[repr(C)]
pub struct Modifier(c_void);

pub const SLANG_CPP_SOURCE: c_int = 13;
pub const SLANG_SOURCE_LANGUAGE_SLANG: c_int = 1;
pub const SLANG_DECL_KIND_FUNC: c_uint = 2;
pub const SLANG_MODIFIER_IN: c_uint = 8;
pub const SLANG_MODIFIER_OUT: c_uint = 9;
pub const SLANG_MODIFIER_INOUT: c_uint = 10;

pub const TYPE_KIND_STRUCT: c_uint = 1;
pub const TYPE_KIND_ARRAY: c_uint = 2;
pub const TYPE_KIND_MATRIX: c_uint = 3;
pub const TYPE_KIND_VECTOR: c_uint = 4;
pub const TYPE_KIND_SCALAR: c_uint = 5;

#[link(name = "slang")]
unsafe extern "C" {
    fn spCreateSession(deprecated: *const c_char) -> *mut SlangSession;
    fn spDestroySession(s: *mut SlangSession);
    fn spCreateCompileRequest(s: *mut SlangSession) -> *mut SlangCompileRequest;
    fn spDestroyCompileRequest(r: *mut SlangCompileRequest);
    fn spSetCodeGenTarget(r: *mut SlangCompileRequest, target: c_int);
    fn spAddSearchPath(r: *mut SlangCompileRequest, dir: *const c_char);
    fn spAddTranslationUnit(r: *mut SlangCompileRequest, lang: c_int, name: *const c_char) -> c_int;
    fn spAddTranslationUnitSourceFile(r: *mut SlangCompileRequest, tu: c_int, path: *const c_char);
    fn spAddTranslationUnitSourceString(r: *mut SlangCompileRequest, tu: c_int, path: *const c_char, source: *const c_char);
    fn spCompile(r: *mut SlangCompileRequest) -> i32;
    fn spGetDiagnosticOutput(r: *mut SlangCompileRequest) -> *const c_char;
    fn spGetReflection(r: *mut SlangCompileRequest) -> *mut SlangReflection;

    fn spReflection_FindFunctionByName(r: *mut SlangReflection, name: *const c_char) -> *mut Func;
    fn spReflectionFunction_asDecl(f: *mut Func) -> *mut Decl;
    fn spReflectionFunction_GetName(f: *mut Func) -> *const c_char;
    fn spReflectionFunction_GetUserAttributeCount(f: *mut Func) -> c_uint;
    fn spReflectionFunction_GetUserAttribute(f: *mut Func, i: c_uint) -> *mut Attr;
    fn spReflectionFunction_GetParameterCount(f: *mut Func) -> c_uint;
    fn spReflectionFunction_GetParameter(f: *mut Func, i: c_uint) -> *mut Var;
    fn spReflectionFunction_GetResultType(f: *mut Func) -> *mut Type;

    fn spReflectionDecl_getChildrenCount(d: *mut Decl) -> c_uint;
    fn spReflectionDecl_getChild(d: *mut Decl, i: c_uint) -> *mut Decl;
    fn spReflectionDecl_getKind(d: *mut Decl) -> c_uint;
    fn spReflectionDecl_getName(d: *mut Decl) -> *const c_char;
    fn spReflectionDecl_getParent(d: *mut Decl) -> *mut Decl;
    fn spReflectionDecl_castToFunction(d: *mut Decl) -> *mut Func;

    fn spReflectionVariable_GetName(v: *mut Var) -> *const c_char;
    fn spReflectionVariable_GetType(v: *mut Var) -> *mut Type;
    fn spReflectionVariable_FindModifier(v: *mut Var, id: c_uint) -> *mut Modifier;
    fn spReflectionVariable_GetUserAttributeCount(v: *mut Var) -> c_uint;
    fn spReflectionVariable_GetUserAttribute(v: *mut Var, i: c_uint) -> *mut Attr;

    fn spReflectionType_GetKind(t: *mut Type) -> c_uint;
    fn spReflectionType_GetName(t: *mut Type) -> *const c_char;
    fn spReflectionType_GetFullName(t: *mut Type, out: *mut *mut c_void) -> i32;
    fn spReflectionType_GetScalarType(t: *mut Type) -> c_uint;
    fn spReflectionType_GetElementCount(t: *mut Type) -> usize;
    fn spReflectionType_GetElementType(t: *mut Type) -> *mut Type;
    fn spReflectionType_GetRowCount(t: *mut Type) -> c_uint;
    fn spReflectionType_GetColumnCount(t: *mut Type) -> c_uint;
    fn spReflectionType_GetFieldCount(t: *mut Type) -> c_uint;
    fn spReflectionType_GetFieldByIndex(t: *mut Type, i: c_uint) -> *mut Var;

    fn spReflectionUserAttribute_GetName(a: *mut Attr) -> *const c_char;
    fn spReflectionUserAttribute_GetArgumentCount(a: *mut Attr) -> c_uint;
    fn spReflectionUserAttribute_GetArgumentValueInt(a: *mut Attr, i: c_uint, out: *mut c_int) -> i32;
    fn spReflectionUserAttribute_GetArgumentValueString(a: *mut Attr, i: c_uint, size: *mut usize) -> *const c_char;
}

fn s(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned() }
}

// ---------------------------------------------------------------------------
// Safe-ish wrappers (pointers stay valid while the Module is alive)
// ---------------------------------------------------------------------------
pub struct Module {
    session: *mut SlangSession,
    request: *mut SlangCompileRequest,
    reflection: *mut SlangReflection,
}

impl Module {
    /// Front-end compiles `sources` as one module (translation unit), plus optional extra
    /// source strings, and returns the reflection.
    pub fn load(search_paths: &[&str], sources: &[&str], extra: &[(&str, &str)]) -> Result<Module, String> {
        unsafe {
            let session = spCreateSession(std::ptr::null());
            let request = spCreateCompileRequest(session);
            spSetCodeGenTarget(request, SLANG_CPP_SOURCE);
            for p in search_paths {
                let c = CString::new(*p).unwrap();
                spAddSearchPath(request, c.as_ptr());
            }
            let tu = spAddTranslationUnit(request, SLANG_SOURCE_LANGUAGE_SLANG, std::ptr::null());
            for f in sources {
                let c = CString::new(*f).unwrap();
                spAddTranslationUnitSourceFile(request, tu, c.as_ptr());
            }
            for (name, src) in extra {
                let (n, c) = (CString::new(*name).unwrap(), CString::new(*src).unwrap());
                spAddTranslationUnitSourceString(request, tu, n.as_ptr(), c.as_ptr());
            }
            let rc = spCompile(request);
            let diag = s(spGetDiagnosticOutput(request));
            if rc < 0 {
                spDestroyCompileRequest(request);
                spDestroySession(session);
                return Err(diag);
            }
            let reflection = spGetReflection(request);
            Ok(Module { session, request, reflection })
        }
    }

    pub fn find_function(&self, name: &str) -> Option<FuncRef> {
        let c = CString::new(name).unwrap();
        let f = unsafe { spReflection_FindFunctionByName(self.reflection, c.as_ptr()) };
        (!f.is_null()).then_some(FuncRef(f))
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        unsafe {
            spDestroyCompileRequest(self.request);
            spDestroySession(self.session);
        }
    }
}

#[derive(Clone, Copy)]
pub struct FuncRef(*mut Func);
#[derive(Clone, Copy)]
pub struct DeclRef(*mut Decl);
#[derive(Clone, Copy)]
pub struct VarRef(*mut Var);
#[derive(Clone, Copy)]
pub struct TypeRef(*mut Type);

/// A user attribute with its arguments rendered as strings.
#[derive(Debug, Clone)]
pub struct Attribute {
    pub name: String,
    pub args: Vec<String>,
}

fn read_attr(a: *mut Attr) -> Attribute {
    unsafe {
        let name = s(spReflectionUserAttribute_GetName(a));
        let n = spReflectionUserAttribute_GetArgumentCount(a);
        let args = (0..n)
            .map(|i| {
                let mut len = 0usize;
                let p = spReflectionUserAttribute_GetArgumentValueString(a, i, &mut len);
                if !p.is_null() {
                    String::from_utf8_lossy(std::slice::from_raw_parts(p as *const u8, len)).trim_matches('"').to_string()
                } else {
                    let mut v: c_int = 0;
                    if spReflectionUserAttribute_GetArgumentValueInt(a, i, &mut v) >= 0 { v.to_string() } else { "?".into() }
                }
            })
            .collect();
        Attribute { name, args }
    }
}

impl FuncRef {
    pub fn name(&self) -> String {
        s(unsafe { spReflectionFunction_GetName(self.0) })
    }
    pub fn decl(&self) -> DeclRef {
        DeclRef(unsafe { spReflectionFunction_asDecl(self.0) })
    }
    pub fn attributes(&self) -> Vec<Attribute> {
        let n = unsafe { spReflectionFunction_GetUserAttributeCount(self.0) };
        (0..n).map(|i| read_attr(unsafe { spReflectionFunction_GetUserAttribute(self.0, i) })).collect()
    }
    pub fn params(&self) -> Vec<VarRef> {
        let n = unsafe { spReflectionFunction_GetParameterCount(self.0) };
        (0..n).map(|i| VarRef(unsafe { spReflectionFunction_GetParameter(self.0, i) })).collect()
    }
    pub fn returns_void(&self) -> bool {
        self.result_text() == "void"
    }
    /// Slang spelling of the result type (`void` when reflection has none).
    pub fn result_text(&self) -> String {
        let t = unsafe { spReflectionFunction_GetResultType(self.0) };
        if t.is_null() { "void".into() } else { TypeRef(t).text() }
    }
}

impl DeclRef {
    pub fn parent(&self) -> Option<DeclRef> {
        let p = unsafe { spReflectionDecl_getParent(self.0) };
        (!p.is_null()).then_some(DeclRef(p))
    }
    pub fn name(&self) -> String {
        s(unsafe { spReflectionDecl_getName(self.0) })
    }
    pub fn children(&self) -> Vec<DeclRef> {
        let n = unsafe { spReflectionDecl_getChildrenCount(self.0) };
        (0..n).map(|i| DeclRef(unsafe { spReflectionDecl_getChild(self.0, i) })).collect()
    }
    pub fn as_function(&self) -> Option<FuncRef> {
        if unsafe { spReflectionDecl_getKind(self.0) } != SLANG_DECL_KIND_FUNC {
            return None;
        }
        let f = unsafe { spReflectionDecl_castToFunction(self.0) };
        (!f.is_null()).then_some(FuncRef(f))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
    InOut,
}

impl VarRef {
    pub fn name(&self) -> String {
        s(unsafe { spReflectionVariable_GetName(self.0) })
    }
    pub fn ty(&self) -> TypeRef {
        TypeRef(unsafe { spReflectionVariable_GetType(self.0) })
    }
    pub fn direction(&self) -> Direction {
        let has = |m| !unsafe { spReflectionVariable_FindModifier(self.0, m) }.is_null();
        if has(SLANG_MODIFIER_INOUT) || (has(SLANG_MODIFIER_IN) && has(SLANG_MODIFIER_OUT)) {
            Direction::InOut
        } else if has(SLANG_MODIFIER_OUT) {
            Direction::Out
        } else {
            Direction::In
        }
    }
    pub fn attributes(&self) -> Vec<Attribute> {
        let n = unsafe { spReflectionVariable_GetUserAttributeCount(self.0) };
        (0..n).map(|i| read_attr(unsafe { spReflectionVariable_GetUserAttribute(self.0, i) })).collect()
    }
}

/// Scalar type: (Slang spelling, size in bytes).
fn scalar(code: c_uint) -> Option<(&'static str, usize)> {
    Some(match code {
        2 => ("bool", 4),
        3 => ("int", 4),
        4 => ("uint", 4),
        5 => ("int64_t", 8),
        6 => ("uint64_t", 8),
        7 => ("half", 2),
        8 => ("float", 4),
        9 => ("double", 8),
        10 => ("int8_t", 1),
        11 => ("uint8_t", 1),
        12 => ("int16_t", 2),
        13 => ("uint16_t", 2),
        _ => return None,
    })
}

impl TypeRef {
    pub fn kind(&self) -> c_uint {
        unsafe { spReflectionType_GetKind(self.0) }
    }
    pub fn name(&self) -> String {
        s(unsafe { spReflectionType_GetName(self.0) })
    }
    /// Slang source spelling of the type (for codegen).
    /// Fully qualified spelling including generic arguments, e.g. `Lookup<Transform>`.
    pub fn full_name(&self) -> String {
        // ISlangBlob vtable: queryInterface, addRef, release, getBufferPointer, getBufferSize
        type BufFn = unsafe extern "system" fn(*mut c_void) -> *const c_void;
        type SizeFn = unsafe extern "system" fn(*mut c_void) -> usize;
        type RelFn = unsafe extern "system" fn(*mut c_void) -> u32;
        unsafe {
            let mut blob: *mut c_void = std::ptr::null_mut();
            if spReflectionType_GetFullName(self.0, &mut blob) < 0 || blob.is_null() {
                return self.name();
            }
            let vt = *(blob as *const *const *const c_void);
            let ptr = std::mem::transmute::<*const c_void, BufFn>(*vt.add(3))(blob) as *const u8;
            let len = std::mem::transmute::<*const c_void, SizeFn>(*vt.add(4))(blob);
            let text = String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).trim_end_matches('\0').to_string();
            std::mem::transmute::<*const c_void, RelFn>(*vt.add(2))(blob);
            text
        }
    }
    pub fn text(&self) -> String {
        unsafe {
            match self.kind() {
                TYPE_KIND_SCALAR => scalar(spReflectionType_GetScalarType(self.0)).map(|s| s.0.to_string()).unwrap_or_else(|| self.name()),
                TYPE_KIND_VECTOR => {
                    let e = TypeRef(spReflectionType_GetElementType(self.0));
                    format!("vector<{},{}>", e.text(), spReflectionType_GetElementCount(self.0))
                }
                TYPE_KIND_MATRIX => {
                    let e = TypeRef(spReflectionType_GetElementType(self.0));
                    format!("matrix<{},{},{}>", e.text(), spReflectionType_GetRowCount(self.0), spReflectionType_GetColumnCount(self.0))
                }
                // fixed arrays of scalars: schema `Array(T, n)` fields (P1)
                TYPE_KIND_ARRAY => {
                    let e = TypeRef(spReflectionType_GetElementType(self.0));
                    format!("{}[{}]", e.text(), spReflectionType_GetElementCount(self.0))
                }
                _ => self.name(),
            }
        }
    }
    /// C-layout size of a column element (scalars, vectors, matrices). None for structs.
    pub fn column_size(&self) -> Option<usize> {
        unsafe {
            match self.kind() {
                TYPE_KIND_SCALAR => scalar(spReflectionType_GetScalarType(self.0)).map(|s| s.1),
                TYPE_KIND_VECTOR => {
                    TypeRef(spReflectionType_GetElementType(self.0)).column_size().map(|e| e * spReflectionType_GetElementCount(self.0))
                }
                TYPE_KIND_MATRIX => TypeRef(spReflectionType_GetElementType(self.0))
                    .column_size()
                    .map(|e| e * (spReflectionType_GetRowCount(self.0) * spReflectionType_GetColumnCount(self.0)) as usize),
                TYPE_KIND_ARRAY => {
                    let e = TypeRef(spReflectionType_GetElementType(self.0));
                    // arrays of scalars only (the schema flattens arrays to scalar lanes)
                    if e.kind() != TYPE_KIND_SCALAR {
                        return None;
                    }
                    e.column_size().map(|s| s * spReflectionType_GetElementCount(self.0))
                }
                _ => None,
            }
        }
    }
    pub fn fields(&self) -> Vec<VarRef> {
        if self.kind() != TYPE_KIND_STRUCT {
            return vec![];
        }
        let n = unsafe { spReflectionType_GetFieldCount(self.0) };
        (0..n).map(|i| VarRef(unsafe { spReflectionType_GetFieldByIndex(self.0, i) })).collect()
    }
}
