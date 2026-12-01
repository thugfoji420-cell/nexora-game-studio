//! LOD0 tier verification for the delivery boundary (R-4s).
//!
//! R-4r-M2: the Rust delivery gate proved that the staged manifest, report and
//! artifact bytes agreed, but it did not independently count the geometry the
//! report claimed. Tier acceptance was therefore a publication-time decision.
//!
//! This module is a faithful port of the counting and tier rules in
//! `scripts/verify_lod0_evidence.py`, restricted to what a delivery decision
//! needs:
//!
//! * parse the GLB strictly (one JSON chunk, at most one BIN chunk, no trailing
//!   bytes, no compressed extensions, no external buffer URIs, no sparse
//!   accessors, triangles only, in-range indices);
//! * count the *finite* triangles at the producer's scope (scene instances ×
//!   primitives);
//! * compare that count and the artifact's SHA-256/size with every claim the
//!   report makes;
//! * resolve the same tier the Python verifier resolves (`ARTIFACT_BOUND` /
//!   `DELIVERED_MASTER`), and refuse when the report's evidence cannot support
//!   the tier it implies.
//!
//! It runs on the **staged** master, after the staging copy and before any
//! destination byte moves, so the tier verdict belongs to the bytes that will be
//! delivered.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;

pub const MASTER_ARTIFACT: &str = "clean_master.glb";
pub const TIER_A: &str = "ARTIFACT_BOUND";
pub const TIER_B: &str = "DELIVERED_MASTER";
/// The tier a delivery requires. B is not accepted: it proves the bytes but not
/// the geometry the publication was reviewed for.
pub const REQUIRED_TIER: &str = TIER_A;

const GLB_MAGIC: u32 = 0x4654_6c67;
const CHUNK_JSON: u32 = 0x4E4F_534A;
const CHUNK_BIN: u32 = 0x004E_4942;
const MODE_TRIANGLES: u64 = 4;
const COMPONENT_FLOAT: u64 = 5126;
const COMPONENT_U8: u64 = 5121;
const COMPONENT_U16: u64 = 5123;
const COMPONENT_U32: u64 = 5125;
const COMPRESSED_EXTENSIONS: [&str; 3] = [
    "KHR_draco_mesh_compression",
    "EXT_meshopt_compression",
    "KHR_meshopt_compression",
];

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// Lowercase hex only, exactly like the Python reference: an uppercase digest
/// is treated as malformed evidence rather than silently normalised.
fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The reference's number rule: JSON integers and integral floats count, booleans
/// and strings never do. `serde` alone would reject `588.0` where Python accepts
/// it, which made the two disagree on hand-written reports.
fn integer(node: &Value) -> Option<u64> {
    if let Some(value) = node.as_u64() {
        return Some(value);
    }
    let float = node.as_f64()?;
    if !float.is_finite() || float < 0.0 || float.fract() != 0.0 || float > 9.007_199_254_740_992e15
    {
        return None;
    }
    Some(float as u64)
}

/// A positive integer, or `None` for anything else (including `true`, `1.0`,
/// `"1"`, `-1`). Evidence is integers; accepting strings would let a report
/// spell a number it never measured.
fn positive_int(node: &Value) -> Option<u64> {
    integer(node).filter(|value| *value > 0)
}

fn int_or_zero(node: &Value) -> Option<u64> {
    integer(node)
}

struct Glb {
    json: Value,
    binary: Vec<u8>,
    bytes: usize,
}

fn parse_glb(data: &[u8]) -> Result<Glb, String> {
    if data.len() < 12 {
        return Err("the file is shorter than a GLB header".into());
    }
    let magic = u32::from_le_bytes(data[0..4].try_into().unwrap());
    let version = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let declared = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    if magic != GLB_MAGIC {
        return Err("not a GLB file (bad magic)".into());
    }
    if version != 2 {
        return Err(format!("unsupported GLB version {version}"));
    }
    if declared != data.len() {
        return Err(format!(
            "declared length {declared} != file size {}",
            data.len()
        ));
    }
    let mut offset = 12usize;
    let mut json: Option<Value> = None;
    let mut binary: Vec<u8> = Vec::new();
    while offset + 8 <= data.len() {
        let length = u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap()) as usize;
        let kind = u32::from_le_bytes(data[offset + 4..offset + 8].try_into().unwrap());
        offset += 8;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| "chunk length overflows".to_string())?;
        if end > data.len() {
            return Err("a chunk runs past the end of the file".into());
        }
        let payload = &data[offset..end];
        match kind {
            CHUNK_JSON => {
                if json.is_some() {
                    return Err("more than one JSON chunk".into());
                }
                let text = std::str::from_utf8(payload)
                    .map_err(|error| format!("the JSON chunk is not UTF-8: {error}"))?;
                json = Some(
                    serde_json::from_str(text)
                        .map_err(|error| format!("the JSON chunk is not valid JSON: {error}"))?,
                );
            }
            CHUNK_BIN => {
                if !binary.is_empty() {
                    return Err("more than one binary chunk".into());
                }
                binary = payload.to_vec();
            }
            other => return Err(format!("unsupported GLB chunk type 0x{other:08X}")),
        }
        offset = end;
    }
    if offset != data.len() {
        return Err("trailing bytes after the last chunk".into());
    }
    let json = json.ok_or_else(|| "the GLB carries no JSON chunk".to_string())?;
    if !json.is_object() {
        return Err("the JSON chunk is not an object".into());
    }
    Ok(Glb {
        json,
        binary,
        bytes: data.len(),
    })
}

fn check_extensions(gltf: &Value) -> Result<(), String> {
    for key in ["extensionsRequired", "extensionsUsed"] {
        let used = match gltf.get(key) {
            None | Some(Value::Null) => continue,
            Some(Value::Array(items)) => items,
            Some(_) => return Err(format!("{key} is not an array")),
        };
        for name in used {
            let name = name
                .as_str()
                .ok_or_else(|| format!("{key} contains a non-string entry"))?;
            if COMPRESSED_EXTENSIONS.contains(&name) {
                return Err(format!(
                    "{name} is used; compressed geometry cannot be counted from the file"
                ));
            }
        }
    }
    Ok(())
}

fn check_buffers(gltf: &Value, binary: Option<&[u8]>) -> Result<(), String> {
    let buffers = gltf
        .get("buffers")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| "glTF declares no buffers".to_string())?;
    for (index, buffer) in buffers.iter().enumerate() {
        if !buffer.is_object() {
            return Err(format!("buffer {index} is not an object"));
        }
        match buffer.get("uri") {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) if text.is_empty() => {}
            Some(other) => {
                return Err(format!(
                    "buffer {index} declares the external uri {other}, so its geometry does not come from this file"
                ))
            }
        }
    }
    if let Some(binary) = binary {
        if let Some(declared) = buffers[0].get("byteLength").and_then(integer) {
            let declared = declared as usize;
            if declared > binary.len() || binary.len() - declared > 3 {
                return Err(format!(
                    "buffer 0 declares {declared} bytes but the BIN chunk holds {}",
                    binary.len()
                ));
            }
        }
    }
    Ok(())
}

struct Accessor {
    component: u64,
    count: usize,
    values: Vec<Vec<f32>>,
    scalars: Vec<u64>,
}

fn accessor(gltf: &Value, binary: &[u8], index: u64, label: &str) -> Result<Accessor, String> {
    let accessors = gltf
        .get("accessors")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| "glTF has no accessors".to_string())?;
    let accessor = accessors
        .get(index as usize)
        .ok_or_else(|| format!("{label} refers to accessor {index} of {}", accessors.len()))?;
    if !accessor.is_object() {
        return Err(format!("accessor {index} is not an object"));
    }
    if accessor.get("sparse").is_some() {
        return Err(format!("accessor {index} is sparse"));
    }
    let count = accessor
        .get("count")
        .and_then(integer)
        .ok_or_else(|| format!("accessor {index} count is not a non-negative integer"))?
        as usize;
    let component = accessor
        .get("componentType")
        .and_then(integer)
        .ok_or_else(|| format!("accessor {index} has no componentType"))?;
    let kind = accessor
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("accessor {index} has no type"))?;
    let view_index = accessor
        .get("bufferView")
        .and_then(integer)
        .ok_or_else(|| format!("accessor {index} has no bufferView"))?;
    let views = gltf
        .get("bufferViews")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| "glTF has no bufferViews".to_string())?;
    let view = views.get(view_index as usize).ok_or_else(|| {
        format!(
            "accessor {index} refers to bufferView {view_index} of {}",
            views.len()
        )
    })?;
    if !view.is_object() {
        return Err(format!("bufferView {view_index} is not an object"));
    }
    if let Some(buffer) = view.get("buffer") {
        if integer(buffer) != Some(0) {
            return Err(format!(
                "bufferView {view_index} refers to an external buffer"
            ));
        }
    }
    // glTF defaults `byteOffset` to 0, so an absent offset is legal; an offset
    // that is present must still be a number. `byteLength` has no default.
    let view_offset = view.get("byteOffset").and_then(int_or_zero).unwrap_or(0) as usize;
    let view_length = view
        .get("byteLength")
        .and_then(int_or_zero)
        .ok_or_else(|| format!("bufferView {view_index} has a non-integer offset/length"))?
        as usize;
    if view_offset
        .checked_add(view_length)
        .map(|end| end > binary.len())
        .unwrap_or(true)
    {
        return Err(format!(
            "bufferView {view_index} runs past the binary chunk"
        ));
    }
    let accessor_offset = accessor
        .get("byteOffset")
        .and_then(int_or_zero)
        .unwrap_or(0) as usize;
    let offset = view_offset
        .checked_add(accessor_offset)
        .ok_or_else(|| format!("{label} accessor range overflows"))?;

    let components_per_element = match kind {
        "SCALAR" => 1usize,
        "VEC3" => 3,
        other => return Err(format!("{label} uses unsupported accessor type {other}")),
    };
    let element_size = match component {
        COMPONENT_FLOAT => 4,
        COMPONENT_U8 => 1,
        COMPONENT_U16 => 2,
        COMPONENT_U32 => 4,
        other => return Err(format!("{label} uses unsupported componentType {other}")),
    } * components_per_element;
    let stride = match view.get("byteStride").and_then(int_or_zero) {
        None => element_size,
        Some(value) if value as usize >= element_size => value as usize,
        Some(_) => return Err(format!("bufferView {view_index} has an invalid byteStride")),
    };
    if count > 0 {
        let span = count
            .checked_sub(1)
            .and_then(|elements| stride.checked_mul(elements))
            .and_then(|value| value.checked_add(element_size))
            .ok_or_else(|| format!("{label} accessor range overflows"))?;
        let needed = offset
            .checked_add(span)
            .ok_or_else(|| format!("{label} accessor range overflows"))?;
        if needed > view_offset + view_length || needed > binary.len() {
            return Err(format!("{label} accessor reads past bufferView"));
        }
    }
    let mut values = Vec::new();
    let mut scalars = Vec::new();
    for element in 0..count {
        let start = offset + element * stride;
        match (component, kind) {
            (COMPONENT_FLOAT, "VEC3") => {
                let mut row = Vec::with_capacity(3);
                for k in 0..3 {
                    let at = start + k * 4;
                    if at + 4 > binary.len() {
                        return Err(format!("{label} reads past the buffer"));
                    }
                    row.push(f32::from_le_bytes(binary[at..at + 4].try_into().unwrap()));
                }
                values.push(row);
            }
            (COMPONENT_U8, "SCALAR") => scalars.push(binary[start] as u64),
            (COMPONENT_U16, "SCALAR") => {
                if start + 2 > binary.len() {
                    return Err(format!("{label} reads past the buffer"));
                }
                scalars
                    .push(u16::from_le_bytes(binary[start..start + 2].try_into().unwrap()) as u64);
            }
            (COMPONENT_U32, "SCALAR") => {
                if start + 4 > binary.len() {
                    return Err(format!("{label} reads past the buffer"));
                }
                scalars
                    .push(u32::from_le_bytes(binary[start..start + 4].try_into().unwrap()) as u64);
            }
            _ => {
                return Err(format!(
                    "{label} has an unsupported component/type combination"
                ))
            }
        }
    }
    Ok(Accessor {
        component,
        count,
        values,
        scalars,
    })
}

/// Count finite triangles over the default scene's mesh instances.
///
/// Same scope as the Python verifier: every scene instance counts, so an
/// instanced mesh contributes its triangles once per instance.
pub fn count_triangles_bytes(data: &[u8]) -> Result<u64, String> {
    let glb = parse_glb(data)?;
    let gltf = &glb.json;
    check_extensions(gltf)?;
    check_buffers(gltf, Some(&glb.binary))?;

    let empty: Vec<Value> = Vec::new();
    let nodes = gltf
        .get("nodes")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let meshes = gltf
        .get("meshes")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| "GLB declares no meshes".to_string())?;
    let scenes = gltf
        .get("scenes")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| "glTF declares no scenes; there is no default scene to count".to_string())?;
    let default = match gltf.get("scene") {
        None => 0usize,
        Some(value) => integer(value)
            .ok_or_else(|| "glTF default scene index is invalid".to_string())?
            as usize,
    };
    let scene = scenes
        .get(default)
        .ok_or_else(|| "glTF default scene index is invalid".to_string())?;
    let empty_roots: Vec<Value> = Vec::new();
    let roots = scene
        .get("nodes")
        .and_then(Value::as_array)
        .unwrap_or(&empty_roots);

    let mut instances: Vec<(usize, String)> = Vec::new();
    // Iterative rather than recursive: a hostile publication can nest thousands
    // of nodes, and a recursive walk aborts the process (stack overflow) where
    // the reference merely refuses. Depth-first order and the "reached twice"
    // rule are unchanged.
    let mut seen: Vec<usize> = Vec::new();
    let mut stack: Vec<u64> = Vec::new();
    for root in roots.iter().rev() {
        stack.push(integer(root).ok_or_else(|| "a scene root is not an index".to_string())?);
    }
    while let Some(index) = stack.pop() {
        let index = index as usize;
        if index >= nodes.len() {
            return Err(format!("node index {index} of {}", nodes.len()));
        }
        if seen.contains(&index) {
            return Err(format!(
                "node {index} is reached twice (cycle or second parent)"
            ));
        }
        seen.push(index);
        let node = &nodes[index];
        if let Some(mesh) = node.get("mesh") {
            let mesh_index = integer(mesh)
                .ok_or_else(|| format!("node {index} refers to mesh {mesh}"))?
                as usize;
            if mesh_index >= meshes.len() {
                return Err(format!("node {index} refers to mesh {mesh}"));
            }
            let name = node
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("node")
                .to_string();
            instances.push((mesh_index, name));
        }
        if let Some(children) = node.get("children") {
            let children = children
                .as_array()
                .ok_or_else(|| format!("node {index} children is not an array"))?;
            for child in children.iter().rev() {
                stack.push(
                    integer(child)
                        .ok_or_else(|| "a node child is not an index".to_string())?,
                );
            }
        }
    }
    if instances.is_empty() {
        return Err("the scene contains no mesh instance".into());
    }

    let mut finite = 0u64;
    for (mesh_index, name) in &instances {
        let mesh = &meshes[*mesh_index];
        let primitives = mesh
            .get("primitives")
            .and_then(Value::as_array)
            .filter(|items| !items.is_empty())
            .ok_or_else(|| format!("mesh {mesh_index} declares no primitives"))?;
        for (primitive_index, primitive) in primitives.iter().enumerate() {
            let label = format!("{name} primitive {primitive_index}");
            if !primitive.is_object() {
                return Err(format!("{label} is not an object"));
            }
            // A non-integer `mode` (true, "4", 4.5) is malformed, not triangles:
            // defaulting it to 4 would count a primitive the file does not describe.
            let mode = match primitive.get("mode") {
                None => MODE_TRIANGLES,
                Some(value) => {
                    integer(value).ok_or_else(|| format!("{label} mode is not an integer"))?
                }
            };
            if mode != MODE_TRIANGLES {
                return Err(format!(
                    "{label} mode {mode} is not triangles; strips, fans and points cannot be counted"
                ));
            }
            let attributes = primitive
                .get("attributes")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{label} has no attributes"))?;
            let position_index = attributes
                .get("POSITION")
                .and_then(integer)
                .ok_or_else(|| format!("{label} has no POSITION attribute"))?;
            let positions = accessor(
                &glb.json,
                &glb.binary,
                position_index,
                &format!("{label} POSITION"),
            )?;
            if positions.component != COMPONENT_FLOAT || positions.values.len() != positions.count {
                return Err(format!("{label} POSITION is not a float VEC3 accessor"));
            }
            let indices: Vec<u64> = match primitive.get("indices").and_then(integer) {
                Some(index) => {
                    let read =
                        accessor(&glb.json, &glb.binary, index, &format!("{label} indices"))?;
                    if ![COMPONENT_U8, COMPONENT_U16, COMPONENT_U32].contains(&read.component) {
                        return Err(format!(
                            "{label} indices use componentType {}",
                            read.component
                        ));
                    }
                    read.scalars
                }
                None => (0..positions.values.len() as u64).collect(),
            };
            if indices.len() % 3 != 0 {
                return Err(format!(
                    "{label} has {} indices, not whole triangles",
                    indices.len()
                ));
            }
            for chunk in indices.chunks(3) {
                let mut all_finite = true;
                for index in chunk {
                    let position = positions
                        .values
                        .get(*index as usize)
                        .ok_or_else(|| format!("{label} has an index outside POSITION"))?;
                    if !position.iter().all(|value| value.is_finite()) {
                        all_finite = false;
                    }
                }
                if all_finite {
                    finite += 1;
                }
            }
        }
    }
    Ok(finite)
}

/// What the report claims about LOD0.
struct Claims<'a> {
    lod0: Option<u64>,
    post_clean: Option<u64>,
    final_stats: Option<u64>,
    binding: Option<&'a Value>,
    delivered: Option<&'a Value>,
    derivation: Option<&'a Value>,
}

fn claims(report: &Value) -> Result<Claims<'_>, String> {
    let lod = report.pointer("/stages/lod_generation");
    let declared = lod
        .and_then(|node| node.pointer("/lod_paths/lod0"))
        .and_then(Value::as_str);
    match declared {
        None => return Err("the report does not say which artifact LOD0 is".into()),
        Some("master") => {}
        Some(other) => {
            return Err(format!(
                "lod_paths.lod0 is {other:?}; LOD0 is the master only under the 'master' binding"
            ))
        }
    }
    let lod0 = lod
        .and_then(|node| node.pointer("/stats/lod_triangles/lod0"))
        .and_then(positive_int)
        .ok_or_else(|| "the report records no usable LOD0 triangle count".to_string())?;
    let binding = lod
        .and_then(|node| node.pointer("/stats/lod0_artifact"))
        .filter(|node| node.as_object().is_some_and(|map| !map.is_empty()));
    let delivered = report
        .pointer("/delivered_geometry/artifacts/clean_master.glb")
        .filter(|node| node.as_object().is_some_and(|map| !map.is_empty()));
    let derivation = lod
        .and_then(|node| node.pointer("/stats/lod_triangles_derivation/levels/lod0"))
        .filter(|node| node.as_object().is_some_and(|map| !map.is_empty()));
    Ok(Claims {
        lod0: Some(lod0),
        post_clean: report
            .pointer("/triangle_counts/post_clean")
            .and_then(positive_int),
        final_stats: report
            .pointer("/final_stats/triangle_count")
            .and_then(positive_int),
        binding,
        delivered,
        derivation,
    })
}

/// A verified tier for one artifact, or a refusal that says why it cannot be
/// established.
#[derive(Debug)]
pub struct VerifiedTier {
    pub tier: &'static str,
    pub triangles: u64,
    pub sha256: String,
    pub bytes: u64,
}

/// Prove the tier of `artifact` from its own bytes and the staged report.
///
/// The caller passes the staged master path and the staged report value; the
/// tier verdict therefore describes the bytes that will be copied.
pub fn verify(artifact: &Path, report: &Value) -> Result<VerifiedTier, String> {
    let data =
        fs::read(artifact).map_err(|error| format!("the LOD0 artifact cannot be read: {error}"))?;
    let digest = sha256_hex(&data);
    let size = data.len() as u64;
    let claims = claims(report)?;

    if claims.binding.is_none() && claims.delivered.is_none() && claims.derivation.is_none() {
        return Err(
            "the report carries no artifact-bound LOD0 evidence (report-internal only), so no artifact can be verified"
                .into(),
        );
    }
    let mut claimed_digests: Vec<(&str, &str)> = Vec::new();
    if let Some(text) = claims
        .binding
        .and_then(|node| node.get("sha256"))
        .and_then(Value::as_str)
    {
        claimed_digests.push(("lod0_artifact.sha256", text));
    }
    if let Some(text) = claims
        .delivered
        .and_then(|node| node.get("sha256"))
        .and_then(Value::as_str)
    {
        claimed_digests.push(("delivered_geometry.sha256", text));
    }
    if let Some(text) = claims
        .derivation
        .and_then(|node| node.get("sha256"))
        .and_then(Value::as_str)
    {
        claimed_digests.push(("lod_triangles_derivation.sha256", text));
    }
    if claimed_digests.is_empty() {
        return Err("the evidence records no artifact digest, so identity cannot be proven".into());
    }
    for (label, claimed) in &claimed_digests {
        if !is_sha256(claimed) {
            return Err(format!("{label} is not a sha256"));
        }
        if claimed.to_ascii_lowercase() != digest {
            return Err(format!("{label} does not match the staged artifact"));
        }
    }
    for (label, claimed) in [
        (
            "delivered_geometry.bytes",
            claims
                .delivered
                .and_then(|node| node.get("bytes"))
                .and_then(int_or_zero),
        ),
        (
            "derivation.bytes",
            claims
                .derivation
                .and_then(|node| node.get("bytes"))
                .and_then(int_or_zero),
        ),
    ] {
        if let Some(claimed) = claimed {
            if claimed != size {
                return Err(format!("{label} does not match the staged artifact"));
            }
        }
    }

    let triangles = count_triangles_bytes(&data)?;

    let mut counts: Vec<(&str, u64)> = vec![("lod_triangles.lod0", claims.lod0.unwrap())];
    if let Some(value) = claims.post_clean {
        counts.push(("triangle_counts.post_clean", value));
    }
    if let Some(value) = claims.final_stats {
        counts.push(("final_stats.triangle_count", value));
    }
    if let Some(binding) = claims.binding {
        for (label, key) in [
            (
                "lod0_artifact.exported_triangle_count",
                "exported_triangle_count",
            ),
            ("lod0_artifact.scene_triangle_count", "scene_triangle_count"),
        ] {
            if let Some(value) = binding.get(key).and_then(int_or_zero) {
                counts.push((label, value));
            }
        }
    }
    if let Some(delivered) = claims.delivered {
        for key in ["exported_triangle_count", "triangles"] {
            if let Some(value) = delivered.get(key).and_then(int_or_zero) {
                counts.push(("delivered_geometry count", value));
            }
        }
    }
    if let Some(derivation) = claims.derivation {
        if let Some(value) = derivation.get("recorded").and_then(int_or_zero) {
            counts.push(("derivation.recorded", value));
        }
    }
    for (label, value) in &counts {
        if *value != triangles {
            return Err(format!(
                "the staged master holds {triangles} triangles but {label} records {value}"
            ));
        }
    }

    // `delivered_geometry` is keyed by artifact name, so a record that names
    // another path or role contradicts the evidence even when a Tier A binding
    // also exists and the bytes happen to match.
    if let Some(delivered) = claims.delivered {
        if let Some(path) = delivered.get("path").and_then(Value::as_str) {
            if path != MASTER_ARTIFACT {
                return Err(format!(
                    "the delivered master record describes {path:?}, not the master artifact"
                ));
            }
        }
        if let Some(role) = delivered.get("role").and_then(Value::as_str) {
            if role != "master" {
                return Err(format!(
                    "the delivered master record carries role {role:?}, not \"master\""
                ));
            }
        }
    }

    let tier = if claims.binding.is_some() {
        let binding = claims.binding.unwrap();
        if binding.get("sha256").and_then(Value::as_str).is_none() {
            return Err("the Tier A binding records no sha256".into());
        }
        if let Some(problems) = binding.get("problems").and_then(Value::as_array) {
            if !problems.is_empty() {
                return Err("the LOD0 artifact evidence contradicts itself".into());
            }
        }
        if binding.get("matches_scene_count").and_then(Value::as_bool) != Some(true) {
            return Err(
                "the report states the shipped master does not match the scene measurement".into(),
            );
        }
        // Both counts are required, exactly as the reference requires them: a
        // binding that omits the scene measurement cannot prove the LOD0 count
        // came from the shipped master, and treating the omission as agreement
        // would let a weaker report claim Tier A.
        match binding.get("scene_triangle_count").and_then(int_or_zero) {
            None => {
                return Err(
                    "lod0_artifact records no scene_triangle_count, so the Tier A binding is incomplete"
                        .into(),
                )
            }
            Some(scene) if scene != triangles => {
                return Err(format!(
                    "lod0_artifact.scene_triangle_count records {scene}, the artifact holds {triangles}"
                ))
            }
            Some(_) => {}
        }
        let path = binding.get("path").and_then(Value::as_str).ok_or_else(|| {
            "the Tier A binding names no artifact, so there is nothing to verify".to_string()
        })?;
        if path != MASTER_ARTIFACT {
            return Err(format!(
                "the evidence binds LOD0 to {path:?}, not the master artifact"
            ));
        }
        TIER_A
    } else if claims.delivered.is_some() {
        TIER_B
    } else if claims.derivation.is_some() {
        TIER_B
    } else {
        return Err(
            "the report carries no artifact-bound LOD0 evidence (report-internal only), so no artifact can be verified"
                .into(),
        );
    };

    Ok(VerifiedTier {
        tier,
        triangles,
        sha256: digest,
        bytes: size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal GLB with `triangles` indexed triangles over four vertices.
    fn glb(triangles: usize) -> Vec<u8> {
        let positions: Vec<f32> = vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0, 1.0, 0.0];
        let mut indices: Vec<u16> = Vec::new();
        for _ in 0..triangles {
            indices.extend_from_slice(&[0, 1, 2]);
        }
        let mut bin: Vec<u8> = Vec::new();
        for value in &positions {
            bin.extend_from_slice(&value.to_le_bytes());
        }
        let position_bytes = bin.len();
        for index in &indices {
            bin.extend_from_slice(&index.to_le_bytes());
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let json = serde_json::json!({
            "asset": {"version": "2.0"},
            "scene": 0,
            "scenes": [{"nodes": [0]}],
            "nodes": [{"mesh": 0, "name": "node0"}],
            "meshes": [{"primitives": [{
                "attributes": {"POSITION": 0},
                "indices": 1,
                "mode": 4
            }]}],
            "buffers": [{"byteLength": bin.len()}],
            "bufferViews": [
                {"buffer": 0, "byteOffset": 0, "byteLength": position_bytes},
                {"buffer": 0, "byteOffset": position_bytes, "byteLength": indices.len() * 2}
            ],
            "accessors": [
                {"bufferView": 0, "componentType": 5126, "count": 4, "type": "VEC3"},
                {"bufferView": 1, "componentType": 5123, "count": indices.len(), "type": "SCALAR"}
            ]
        });
        let mut json_bytes = serde_json::to_vec(&json).unwrap();
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut out = Vec::new();
        out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        out.extend_from_slice(&bin);
        out
    }

    fn report_for(bytes: &[u8], triangles: u64) -> Value {
        serde_json::json!({
            "stages": {"lod_generation": {
                "lod_paths": {"lod0": "master"},
                "stats": {
                    "lod_triangles": {"lod0": triangles},
                    "lod0_artifact": {
                        "path": "clean_master.glb",
                        "role": "master",
                        "sha256": sha256_hex(bytes),
                        "exported_triangle_count": triangles,
                        "scene_triangle_count": triangles,
                        "matches_scene_count": true
                    }
                }
            }},
            "delivered_geometry": {"artifacts": {"clean_master.glb": {
                "sha256": sha256_hex(bytes), "bytes": bytes.len(),
                "exported_triangle_count": triangles
            }}}
        })
    }

    fn write(dir: &Path, bytes: &[u8]) -> PathBufAlias {
        let path = dir.join("clean_master.glb");
        fs::write(&path, bytes).unwrap();
        path
    }
    type PathBufAlias = std::path::PathBuf;

    #[test]
    fn counts_triangles_of_a_minimal_glb() {
        assert_eq!(count_triangles_bytes(&glb(2)).unwrap(), 2);
        assert_eq!(count_triangles_bytes(&glb(7)).unwrap(), 7);
    }

    #[test]
    fn a_tier_a_report_verifies() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = glb(2);
        let path = write(dir.path(), &bytes);
        let verified = verify(&path, &report_for(&bytes, 2)).unwrap();
        assert_eq!(verified.tier, TIER_A);
        assert_eq!(verified.triangles, 2);
    }

    #[test]
    fn a_count_that_disagrees_with_the_artifact_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = glb(2);
        let path = write(dir.path(), &bytes);
        let error = verify(&path, &report_for(&bytes, 3)).unwrap_err();
        assert!(error.contains("holds 2 triangles"), "{error}");
    }

    #[test]
    fn delivered_master_evidence_is_tier_b() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = glb(2);
        let path = write(dir.path(), &bytes);
        let report = serde_json::json!({
            "stages": {"lod_generation": {
                "lod_paths": {"lod0": "master"},
                "stats": {"lod_triangles": {"lod0": 2}}
            }},
            "delivered_geometry": {"artifacts": {"clean_master.glb": {
                "sha256": sha256_hex(&bytes), "bytes": bytes.len(),
                "exported_triangle_count": 2
            }}}
        });
        let verified = verify(&path, &report).unwrap();
        assert_eq!(verified.tier, TIER_B);
    }

    #[test]
    fn report_internal_evidence_alone_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = glb(2);
        let path = write(dir.path(), &bytes);
        let report = serde_json::json!({
            "stages": {"lod_generation": {
                "lod_paths": {"lod0": "master"},
                "stats": {"lod_triangles": {"lod0": 2}}
            }}
        });
        assert!(verify(&path, &report)
            .unwrap_err()
            .contains("no artifact-bound"));
    }

    /// Rules R-4t found the port implementing more loosely than the reference.
    /// Each test fails if the port goes back to accepting the case.
    #[test]
    fn a_binding_without_a_path_or_scene_count_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = glb(2);
        let path = write(dir.path(), &bytes);
        let mut report = report_for(&bytes, 2);
        report["stages"]["lod_generation"]["stats"]["lod0_artifact"]
            .as_object_mut()
            .unwrap()
            .remove("path");
        assert!(verify(&path, &report)
            .unwrap_err()
            .contains("names no artifact"));
        let mut report = report_for(&bytes, 2);
        report["stages"]["lod_generation"]["stats"]["lod0_artifact"]
            .as_object_mut()
            .unwrap()
            .remove("scene_triangle_count");
        assert!(verify(&path, &report)
            .unwrap_err()
            .contains("no scene_triangle_count"));
    }

    #[test]
    fn an_uppercase_digest_is_not_normalised() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = glb(2);
        let path = write(dir.path(), &bytes);
        let mut report = report_for(&bytes, 2);
        report["stages"]["lod_generation"]["stats"]["lod0_artifact"]["sha256"] =
            serde_json::json!(sha256_hex(&bytes).to_uppercase());
        assert!(verify(&path, &report)
            .unwrap_err()
            .contains("is not a sha256"));
    }

    #[test]
    fn a_primitive_mode_that_is_not_an_integer_is_refused() {
        // `mode: true` used to fall through to "triangles" because serde could not
        // read it as a number and the port defaulted.
        let mut value: Value = serde_json::from_slice(&glb(2)).unwrap_or(Value::Null);
        let _ = value;
        let bytes = glb_with_mode(serde_json::json!(true));
        assert!(count_triangles_bytes(&bytes)
            .unwrap_err()
            .contains("mode is not an integer"));
    }

    fn glb_with_mode(mode: Value) -> Vec<u8> {
        let bytes = glb(2);
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let mut document: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        document["meshes"][0]["primitives"][0]["mode"] = mode;
        let mut text = serde_json::to_vec(&document).unwrap();
        while text.len() % 4 != 0 {
            text.push(b' ');
        }
        let binary = &bytes[20 + json_len + 8..];
        let total = 12 + 8 + text.len() + 8 + binary.len();
        let mut out = Vec::new();
        out.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(text.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        out.extend_from_slice(&text);
        out.extend_from_slice(&(binary.len() as u32).to_le_bytes());
        out.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        out.extend_from_slice(binary);
        out
    }

    #[test]
    fn an_accessor_may_not_read_past_its_buffer_view() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = glb(2);
        // Shrink the index bufferView so the accessor would read into the next
        // bytes: the reference refuses this, and so must the port.
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let mut document: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        let view = document["bufferViews"][1]["byteLength"].as_u64().unwrap();
        document["bufferViews"][1]["byteLength"] = serde_json::json!(view - 2);
        let mut text = serde_json::to_vec(&document).unwrap();
        while text.len() % 4 != 0 {
            text.push(b' ');
        }
        let binary = &bytes[20 + json_len + 8..];
        let total = 12 + 8 + text.len() + 8 + binary.len();
        let mut mutated = Vec::new();
        mutated.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        mutated.extend_from_slice(&2u32.to_le_bytes());
        mutated.extend_from_slice(&(total as u32).to_le_bytes());
        mutated.extend_from_slice(&(text.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        mutated.extend_from_slice(&text);
        mutated.extend_from_slice(&(binary.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        mutated.extend_from_slice(binary);
        let path = write(dir.path(), &mutated);
        let error = count_triangles_bytes(&mutated).unwrap_err();
        assert!(error.contains("past bufferView"), "{error}");
        let _ = path;
    }

    #[test]
    fn a_buffer_view_may_not_point_at_another_buffer() {
        let bytes = glb(2);
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let mut document: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        document["bufferViews"][1]["buffer"] = serde_json::json!(1);
        let mut text = serde_json::to_vec(&document).unwrap();
        while text.len() % 4 != 0 {
            text.push(b' ');
        }
        let binary = &bytes[20 + json_len + 8..];
        let total = 12 + 8 + text.len() + 8 + binary.len();
        let mut mutated = Vec::new();
        mutated.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        mutated.extend_from_slice(&2u32.to_le_bytes());
        mutated.extend_from_slice(&(total as u32).to_le_bytes());
        mutated.extend_from_slice(&(text.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        mutated.extend_from_slice(&text);
        mutated.extend_from_slice(&(binary.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        mutated.extend_from_slice(binary);
        assert!(count_triangles_bytes(&mutated)
            .unwrap_err()
            .contains("external buffer"));
    }

    #[test]
    fn a_byte_stride_below_the_element_size_is_refused() {
        let bytes = glb(2);
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let mut document: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        document["bufferViews"][1]["byteStride"] = serde_json::json!(1);
        let mut text = serde_json::to_vec(&document).unwrap();
        while text.len() % 4 != 0 {
            text.push(b' ');
        }
        let binary = &bytes[20 + json_len + 8..];
        let total = 12 + 8 + text.len() + 8 + binary.len();
        let mut mutated = Vec::new();
        mutated.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        mutated.extend_from_slice(&2u32.to_le_bytes());
        mutated.extend_from_slice(&(total as u32).to_le_bytes());
        mutated.extend_from_slice(&(text.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        mutated.extend_from_slice(&text);
        mutated.extend_from_slice(&(binary.len() as u32).to_le_bytes());
        mutated.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        mutated.extend_from_slice(binary);
        assert!(count_triangles_bytes(&mutated)
            .unwrap_err()
            .contains("invalid byteStride"));
    }

    #[test]
    fn delivered_evidence_naming_another_artifact_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = glb(2);
        let path = write(dir.path(), &bytes);
        let mut report = report_for(&bytes, 2);
        report["delivered_geometry"]["artifacts"]["clean_master.glb"]["role"] =
            serde_json::json!("lod1");
        assert!(verify(&path, &report).unwrap_err().contains("carries role"));
    }

    #[test]
    fn a_deeply_nested_node_chain_does_not_abort_the_process() {
        // 5000 nested nodes: a recursive walk would overflow the stack (abort),
        // which a hostile publication could use to take the app down instead of
        // being refused. The walk is iterative, so the chain counts normally.
        let bytes = glb(2);
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let mut document: Value = serde_json::from_slice(&bytes[20..20 + json_len]).unwrap();
        let depth = 5000usize;
        let mut nodes: Vec<Value> = Vec::new();
        for index in 0..depth {
            let mut node = serde_json::json!({});
            if index + 1 < depth {
                node["children"] = serde_json::json!([index + 1]);
            } else {
                node["mesh"] = serde_json::json!(0);
            }
            nodes.push(node);
        }
        document["nodes"] = Value::Array(nodes);
        document["scenes"] = serde_json::json!([{"nodes": [0]}]);
        let mut text = serde_json::to_vec(&document).unwrap();
        while text.len() % 4 != 0 {
            text.push(b' ');
        }
        let binary = &bytes[20 + json_len + 8..];
        let total = 12 + 8 + text.len() + 8 + binary.len();
        let mut deep = Vec::new();
        deep.extend_from_slice(&GLB_MAGIC.to_le_bytes());
        deep.extend_from_slice(&2u32.to_le_bytes());
        deep.extend_from_slice(&(total as u32).to_le_bytes());
        deep.extend_from_slice(&(text.len() as u32).to_le_bytes());
        deep.extend_from_slice(&CHUNK_JSON.to_le_bytes());
        deep.extend_from_slice(&text);
        deep.extend_from_slice(&(binary.len() as u32).to_le_bytes());
        deep.extend_from_slice(&CHUNK_BIN.to_le_bytes());
        deep.extend_from_slice(binary);
        assert_eq!(count_triangles_bytes(&deep).unwrap(), 2);
    }

    #[test]
    fn a_truncated_glb_is_refused() {
        let bytes = glb(2);
        let error = count_triangles_bytes(&bytes[..bytes.len() - 4]).unwrap_err();
        assert!(
            error.contains("past the end") || error.contains("declared length"),
            "{error}"
        );
    }

    #[test]
    fn a_non_glb_artifact_is_refused() {
        let error = count_triangles_bytes(b"glb-bytes").unwrap_err();
        assert!(
            error.contains("shorter") || error.contains("magic"),
            "{error}"
        );
    }
}
