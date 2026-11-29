// Flat C ABI over Assimp for se-import (Rust). Loads a scene with the post-processing the engine
// wants (triangles, normals, tangents, joined vertices, cache-friendly order, bounding boxes) and
// exposes meshes, materials and the node hierarchy as plain arrays the caller copies out.
#include <assimp/Importer.hpp>
#include <assimp/material.h>
#include <assimp/postprocess.h>
#include <assimp/scene.h>
#include <cstdint>
#include <cstring>
#include <string>
#include <vector>

namespace {
struct Node {
    int32_t parent;
    float local[16]; // row-major
    std::vector<uint32_t> meshes;
    std::string name;
};

struct Import {
    Assimp::Importer importer;
    const aiScene* scene = nullptr;
    std::vector<Node> nodes; // depth first, parents before children
};

void flatten(Import* im, const aiNode* n, int32_t parent) {
    Node out;
    out.parent = parent;
    const aiMatrix4x4& m = n->mTransformation;
    const float rows[16] = {m.a1, m.a2, m.a3, m.a4, m.b1, m.b2, m.b3, m.b4, m.c1, m.c2, m.c3, m.c4, m.d1, m.d2, m.d3, m.d4};
    std::memcpy(out.local, rows, sizeof rows);
    out.meshes.assign(n->mMeshes, n->mMeshes + n->mNumMeshes);
    out.name = n->mName.C_Str();
    int32_t self = (int32_t)im->nodes.size();
    im->nodes.push_back(std::move(out));
    for (unsigned c = 0; c < n->mNumChildren; ++c)
        flatten(im, n->mChildren[c], self);
}

void copy_str(char* dst, size_t cap, const char* src) {
    if (cap == 0)
        return;
    std::strncpy(dst, src, cap - 1);
    dst[cap - 1] = 0;
}
} // namespace

extern "C" {

struct SeMeshInfo {
    uint32_t vertices;
    uint32_t indices;
    uint32_t material;
    uint32_t has_normals;
    uint32_t has_uvs;
    uint32_t has_tangents;
    uint32_t bones;
    char name[128];
};

struct SeMaterialInfo {
    float base_color[4];
    float emissive[3];
    float metallic;
    float roughness;
    uint32_t double_sided;
    uint32_t alpha_mode; // 0 opaque, 1 blend, 2 mask
    char name[128];
    char base_color_texture[512];
    char normal_texture[512];
};

struct SeNodeInfo {
    int32_t parent;
    float local[16];
    uint32_t mesh_count;
    char name[128];
};

// Loads `path`; null on failure with the message in `err`.
void* se_import_open(const char* path, char* err, size_t err_len) {
    Import* im = new Import();
    unsigned flags = aiProcess_Triangulate | aiProcess_GenSmoothNormals | aiProcess_CalcTangentSpace |
                     aiProcess_JoinIdenticalVertices | aiProcess_ImproveCacheLocality | aiProcess_SortByPType |
                     aiProcess_ValidateDataStructure | aiProcess_FindDegenerates | aiProcess_FindInvalidData |
                     aiProcess_GenBoundingBoxes | aiProcess_LimitBoneWeights;
    // points and lines are dropped: the renderer draws triangles
    im->importer.SetPropertyInteger(AI_CONFIG_PP_SBP_REMOVE, aiPrimitiveType_POINT | aiPrimitiveType_LINE);
    im->scene = im->importer.ReadFile(path, flags);
    if (!im->scene || (im->scene->mFlags & AI_SCENE_FLAGS_INCOMPLETE) || !im->scene->mRootNode) {
        copy_str(err, err_len, im->importer.GetErrorString());
        delete im;
        return nullptr;
    }
    flatten(im, im->scene->mRootNode, -1);
    return im;
}

void se_import_close(void* h) { delete (Import*)h; }

uint32_t se_import_mesh_count(void* h) { return ((Import*)h)->scene->mNumMeshes; }

void se_import_mesh_info(void* h, uint32_t i, SeMeshInfo* out) {
    const aiMesh* m = ((Import*)h)->scene->mMeshes[i];
    out->vertices = m->mNumVertices;
    uint32_t tris = 0;
    for (unsigned f = 0; f < m->mNumFaces; ++f)
        tris += m->mFaces[f].mNumIndices == 3;
    out->indices = 3 * tris;
    out->material = m->mMaterialIndex;
    out->has_normals = m->HasNormals();
    out->has_uvs = m->HasTextureCoords(0);
    out->has_tangents = m->HasTangentsAndBitangents();
    out->bones = m->mNumBones;
    copy_str(out->name, sizeof out->name, m->mName.C_Str());
}

// pos, normal: 3 floats per vertex; uv: 2; tangent: 4 (w = bitangent sign). Any may be null.
void se_import_mesh_vertices(void* h, uint32_t i, float* pos, float* normal, float* uv, float* tangent) {
    const aiMesh* m = ((Import*)h)->scene->mMeshes[i];
    for (unsigned v = 0; v < m->mNumVertices; ++v) {
        if (pos) {
            pos[3 * v] = m->mVertices[v].x;
            pos[3 * v + 1] = m->mVertices[v].y;
            pos[3 * v + 2] = m->mVertices[v].z;
        }
        if (normal && m->HasNormals()) {
            normal[3 * v] = m->mNormals[v].x;
            normal[3 * v + 1] = m->mNormals[v].y;
            normal[3 * v + 2] = m->mNormals[v].z;
        }
        if (uv && m->HasTextureCoords(0)) {
            uv[2 * v] = m->mTextureCoords[0][v].x;
            uv[2 * v + 1] = m->mTextureCoords[0][v].y;
        }
        if (tangent && m->HasTangentsAndBitangents()) {
            aiVector3D t = m->mTangents[v], b = m->mBitangents[v];
            aiVector3D n = m->HasNormals() ? m->mNormals[v] : aiVector3D(0, 0, 1);
            aiVector3D c = n ^ t; // cross: the bitangent of a right-handed frame
            tangent[4 * v] = t.x;
            tangent[4 * v + 1] = t.y;
            tangent[4 * v + 2] = t.z;
            tangent[4 * v + 3] = (c * b) < 0.0f ? -1.0f : 1.0f;
        }
    }
}

// 3 indices per triangle (non-triangle faces skipped).
void se_import_mesh_indices(void* h, uint32_t i, uint32_t* out) {
    const aiMesh* m = ((Import*)h)->scene->mMeshes[i];
    size_t k = 0;
    for (unsigned f = 0; f < m->mNumFaces; ++f) {
        const aiFace& face = m->mFaces[f];
        if (face.mNumIndices != 3)
            continue;
        out[k++] = face.mIndices[0];
        out[k++] = face.mIndices[1];
        out[k++] = face.mIndices[2];
    }
}

uint32_t se_import_material_count(void* h) { return ((Import*)h)->scene->mNumMaterials; }

void se_import_material(void* h, uint32_t i, SeMaterialInfo* out) {
    const aiMaterial* m = ((Import*)h)->scene->mMaterials[i];
    aiColor4D c(1, 1, 1, 1);
    if (aiGetMaterialColor(m, AI_MATKEY_BASE_COLOR, &c) != AI_SUCCESS)
        aiGetMaterialColor(m, AI_MATKEY_COLOR_DIFFUSE, &c);
    float opacity = 1.0f;
    if (aiGetMaterialFloat(m, AI_MATKEY_OPACITY, &opacity) == AI_SUCCESS && opacity < 1.0f)
        c.a *= opacity;
    out->base_color[0] = c.r;
    out->base_color[1] = c.g;
    out->base_color[2] = c.b;
    out->base_color[3] = c.a;
    aiColor4D e(0, 0, 0, 1);
    aiGetMaterialColor(m, AI_MATKEY_COLOR_EMISSIVE, &e);
    out->emissive[0] = e.r;
    out->emissive[1] = e.g;
    out->emissive[2] = e.b;
    out->metallic = 0.0f;
    out->roughness = 1.0f;
    aiGetMaterialFloat(m, AI_MATKEY_METALLIC_FACTOR, &out->metallic);
    aiGetMaterialFloat(m, AI_MATKEY_ROUGHNESS_FACTOR, &out->roughness);
    int two = 0;
    aiGetMaterialInteger(m, AI_MATKEY_TWOSIDED, &two);
    out->double_sided = two != 0;
    aiString mode;
    out->alpha_mode = 0;
    if (aiGetMaterialString(m, "$mat.gltf.alphaMode", 0, 0, &mode) == AI_SUCCESS) {
        std::string s = mode.C_Str();
        out->alpha_mode = s == "BLEND" ? 1 : s == "MASK" ? 2 : 0;
    } else if (c.a < 1.0f) {
        out->alpha_mode = 1;
    }
    aiString name;
    m->Get(AI_MATKEY_NAME, name);
    copy_str(out->name, sizeof out->name, name.C_Str());
    aiString tex;
    out->base_color_texture[0] = 0;
    if (m->GetTexture(aiTextureType_BASE_COLOR, 0, &tex) == AI_SUCCESS || m->GetTexture(aiTextureType_DIFFUSE, 0, &tex) == AI_SUCCESS)
        copy_str(out->base_color_texture, sizeof out->base_color_texture, tex.C_Str());
    out->normal_texture[0] = 0;
    if (m->GetTexture(aiTextureType_NORMALS, 0, &tex) == AI_SUCCESS)
        copy_str(out->normal_texture, sizeof out->normal_texture, tex.C_Str());
}

uint32_t se_import_node_count(void* h) { return (uint32_t)((Import*)h)->nodes.size(); }

void se_import_node(void* h, uint32_t i, SeNodeInfo* out) {
    const Node& n = ((Import*)h)->nodes[i];
    out->parent = n.parent;
    std::memcpy(out->local, n.local, sizeof n.local);
    out->mesh_count = (uint32_t)n.meshes.size();
    copy_str(out->name, sizeof out->name, n.name.c_str());
}

void se_import_node_meshes(void* h, uint32_t i, uint32_t* out) {
    const Node& n = ((Import*)h)->nodes[i];
    std::memcpy(out, n.meshes.data(), n.meshes.size() * sizeof(uint32_t));
}

} // extern "C"
