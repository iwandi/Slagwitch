//! The C shim over Assimp (`shim/se_assimp.cpp`): an opened scene and copies of its arrays.
use std::ffi::{CString, c_char, c_void};
use std::path::Path;

#[repr(C)]
pub struct MeshInfo {
    pub vertices: u32,
    pub indices: u32,
    pub material: u32,
    pub has_normals: u32,
    pub has_uvs: u32,
    pub has_tangents: u32,
    pub bones: u32,
    pub name: [u8; 128],
}

#[repr(C)]
pub struct MaterialInfo {
    pub base_color: [f32; 4],
    pub emissive: [f32; 3],
    pub metallic: f32,
    pub roughness: f32,
    pub double_sided: u32,
    pub alpha_mode: u32,
    pub name: [u8; 128],
    pub base_color_texture: [u8; 512],
    pub normal_texture: [u8; 512],
}

#[repr(C)]
pub struct NodeInfo {
    pub parent: i32,
    pub local: [f32; 16],
    pub mesh_count: u32,
    pub name: [u8; 128],
}

unsafe extern "C" {
    fn se_import_open(path: *const c_char, err: *mut c_char, err_len: usize) -> *mut c_void;
    fn se_import_close(h: *mut c_void);
    fn se_import_mesh_count(h: *mut c_void) -> u32;
    fn se_import_mesh_info(h: *mut c_void, i: u32, out: *mut MeshInfo);
    fn se_import_mesh_vertices(h: *mut c_void, i: u32, pos: *mut f32, normal: *mut f32, uv: *mut f32, tangent: *mut f32);
    fn se_import_mesh_indices(h: *mut c_void, i: u32, out: *mut u32);
    fn se_import_material_count(h: *mut c_void) -> u32;
    fn se_import_material(h: *mut c_void, i: u32, out: *mut MaterialInfo);
    fn se_import_node_count(h: *mut c_void) -> u32;
    fn se_import_node(h: *mut c_void, i: u32, out: *mut NodeInfo);
    fn se_import_node_meshes(h: *mut c_void, i: u32, out: *mut u32);
}

/// A NUL-terminated byte buffer as a string.
pub fn cstr(b: &[u8]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..n]).into_owned()
}

/// An imported scene (closed on drop).
pub struct Import(*mut c_void);

impl Drop for Import {
    fn drop(&mut self) {
        unsafe { se_import_close(self.0) }
    }
}

/// Zeroed plain-old-data (the shim's info structs).
fn zeroed<T>() -> T {
    unsafe { std::mem::zeroed() }
}

impl Import {
    pub fn open(path: &Path) -> Result<Import, String> {
        let p = CString::new(path.to_string_lossy().as_bytes()).map_err(|_| "path contains a NUL byte".to_string())?;
        let mut err = vec![0u8; 1024];
        let h = unsafe { se_import_open(p.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len()) };
        if h.is_null() {
            return Err(format!("{}: {}", path.display(), cstr(&err)));
        }
        Ok(Import(h))
    }
    pub fn mesh_count(&self) -> u32 {
        unsafe { se_import_mesh_count(self.0) }
    }
    /// Mesh `i`: its info, positions, normals (3 per vertex), UVs (2), tangents (4), indices.
    #[allow(clippy::type_complexity)]
    pub fn mesh(&self, i: u32) -> (MeshInfo, Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>, Vec<u32>) {
        let mut info: MeshInfo = zeroed();
        unsafe { se_import_mesh_info(self.0, i, &mut info) };
        let n = info.vertices as usize;
        let (mut pos, mut normal, mut uv, mut tangent) = (vec![0.0; 3 * n], vec![0.0; 3 * n], vec![0.0; 2 * n], vec![0.0; 4 * n]);
        let mut indices = vec![0u32; info.indices as usize];
        unsafe {
            se_import_mesh_vertices(self.0, i, pos.as_mut_ptr(), normal.as_mut_ptr(), uv.as_mut_ptr(), tangent.as_mut_ptr());
            se_import_mesh_indices(self.0, i, indices.as_mut_ptr());
        }
        (info, pos, normal, uv, tangent, indices)
    }
    pub fn material_count(&self) -> u32 {
        unsafe { se_import_material_count(self.0) }
    }
    pub fn material(&self, i: u32) -> MaterialInfo {
        let mut m: MaterialInfo = zeroed();
        unsafe { se_import_material(self.0, i, &mut m) };
        m
    }
    pub fn node_count(&self) -> u32 {
        unsafe { se_import_node_count(self.0) }
    }
    pub fn node(&self, i: u32) -> (NodeInfo, Vec<u32>) {
        let mut n: NodeInfo = zeroed();
        unsafe { se_import_node(self.0, i, &mut n) };
        let mut meshes = vec![0u32; n.mesh_count as usize];
        unsafe { se_import_node_meshes(self.0, i, meshes.as_mut_ptr()) };
        (n, meshes)
    }
}
