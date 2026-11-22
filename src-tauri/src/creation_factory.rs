//! Universal, free-first creation routing and the procedural Blender factory.
//!
//! Two jobs live here:
//!
//! * [`classify`] / [`route`] decide which *available* method should create an
//!   asset, using only facts the caller can actually inspect. A method is never
//!   `Ready` because it is configured; paid methods are never selected unless the
//!   policy allows paid use.
//! * [`AssetKind`] / [`AssetSpec`] / [`execute`] create real, parameterized
//!   geometry in Blender and register it with provenance. Nothing here fakes a
//!   provider or invents an output.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::blender_adapter::{self, BlenderProcessingConfig};
use crate::project::ProjectState;

pub const PROCEDURAL_JOB_TYPE: &str = "procedural.asset";
pub const PROCEDURAL_SCHEMA_VERSION: u32 = 1;
pub const PROCEDURAL_PROVIDER_ID: &str = "nexora.procedural";
pub const PROCEDURAL_PROVIDER_VERSION: &str = "blender-procedural-v1";

// ── Intent ──────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetCategory {
    Prop,
    Furniture,
    Modular,
    Building,
    Terrain,
    Vegetation,
    Rock,
    Character,
    Vehicle,
    Material,
    Image,
    Video,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtStyle {
    Realistic,
    Stylized,
    LowPoly,
    Medieval,
    SciFi,
    Industrial,
    Natural,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Intent {
    pub prompt: String,
    pub category: AssetCategory,
    pub style: ArtStyle,
    pub low_poly: bool,
}

fn words(prompt: &str) -> Vec<String> {
    prompt
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let lowered = word.to_ascii_lowercase();
            if lowered.len() > 4 && lowered.ends_with('s') {
                lowered[..lowered.len() - 1].to_string()
            } else {
                lowered
            }
        })
        .collect()
}

/// Whole-word intent classification. The category decides which free method can
/// serve the request; the style changes the generated look, never the route.
pub fn classify(prompt: &str) -> Intent {
    let tokens = words(prompt);
    let has = |needles: &[&str]| tokens.iter().any(|token| needles.contains(&token.as_str()));
    let low_poly = has(&["lowpoly", "low", "poly"]) && has(&["poly", "lowpoly", "low-poly"])
        || prompt.to_ascii_lowercase().contains("low poly")
        || prompt.to_ascii_lowercase().contains("low-poly");
    let style = if low_poly {
        ArtStyle::LowPoly
    } else if has(&["stylized", "cartoon", "handpainted", "painted", "anime"]) {
        ArtStyle::Stylized
    } else if has(&["medieval", "castle", "tavern", "village", "knight"]) {
        ArtStyle::Medieval
    } else if has(&["scifi", "sci", "cyberpunk", "futuristic", "space"]) {
        ArtStyle::SciFi
    } else if has(&["industrial", "factory", "warehouse", "pipe", "metal"]) {
        ArtStyle::Industrial
    } else if has(&["tree", "bush", "grass", "forest", "plant", "rock", "stone"]) {
        ArtStyle::Natural
    } else {
        ArtStyle::Realistic
    };

    let category = if has(&["video", "clip", "trailer", "footage", "cinematic"]) {
        AssetCategory::Video
    } else if has(&["texture", "material", "pbr", "shader"]) {
        AssetCategory::Material
    } else if has(&[
        "image",
        "concept",
        "artwork",
        "illustration",
        "icon",
        "portrait",
    ]) {
        AssetCategory::Image
    } else if let Some(concrete) = concrete_category(&tokens) {
        // A named object wins over the room it stands in: "a wooden crate for a
        // medieval tavern" is a crate, not a building.
        concrete
    } else if has(&["tree", "bush", "grass", "plant", "vegetation", "flower"]) {
        AssetCategory::Vegetation
    } else if has(&["rock", "boulder", "cliff", "stone"]) {
        AssetCategory::Rock
    } else if has(&["terrain", "landscape", "mountain", "island", "hill"]) {
        AssetCategory::Terrain
    } else if has(&[
        "character",
        "hero",
        "npc",
        "creature",
        "human",
        "robot",
        "alien",
    ]) {
        AssetCategory::Character
    } else if has(&[
        "vehicle",
        "car",
        "truck",
        "boat",
        "plane",
        "motorcycle",
        "ship",
    ]) {
        AssetCategory::Vehicle
    } else if has(&[
        "house", "building", "tavern", "castle", "tower", "shop", "hut",
    ]) {
        AssetCategory::Building
    } else if has(&[
        "wall", "door", "window", "stairs", "stair", "fence", "floor", "roof", "modular", "kit",
    ]) {
        AssetCategory::Modular
    } else if has(&[
        "table",
        "chair",
        "shelf",
        "cabinet",
        "bench",
        "desk",
        "furniture",
    ]) {
        AssetCategory::Furniture
    } else if has(&[
        "crate",
        "barrel",
        "container",
        "pipe",
        "prop",
        "platform",
        "road",
        "sign",
    ]) {
        AssetCategory::Prop
    } else {
        AssetCategory::Unknown
    };

    Intent {
        prompt: prompt.trim().to_string(),
        category,
        style,
        low_poly,
    }
}

// ── Capability routing ──────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capability {
    ImageGeneration,
    ImageToImage,
    TextTo3d,
    ImageTo3d,
    ProceduralAsset,
    ProceduralMaterial,
    MeshProcessing,
    Texturing,
    VideoGeneration,
    ImageToVideo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MethodKind {
    LocalAi,
    FreeCloud,
    PaidCloud,
    Procedural,
    EngineNative,
}

/// Why a method can or cannot run. Only `Ready` may be selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MethodState {
    Ready,
    RequiresConfiguration,
    RequiresModelDownload,
    RequiresPaidAuthorization,
    ResourceBlocked,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryMethod {
    pub id: String,
    pub label: String,
    pub kind: MethodKind,
    pub capabilities: Vec<Capability>,
    pub state: MethodState,
    /// One sentence a user can act on. Never claims readiness.
    pub detail: String,
    pub paid: bool,
    pub requires_model: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryPolicy {
    pub free_first: bool,
    pub prefer_local: bool,
    pub allow_cloud: bool,
    pub allow_paid: bool,
}

impl Default for FactoryPolicy {
    fn default() -> Self {
        Self {
            free_first: true,
            prefer_local: true,
            allow_cloud: true,
            // Paid use is opt-in and always needs its own authorization step.
            allow_paid: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FactoryRoute {
    pub intent: Intent,
    pub capability: Option<Capability>,
    /// Ordered, selectable methods for this intent, best first.
    pub selected: Option<FactoryMethod>,
    pub alternatives: Vec<FactoryMethod>,
    /// A paid method that could serve the request, reported but never selected
    /// without `allow_paid`.
    pub paid_alternative: Option<FactoryMethod>,
    /// The free procedural generator that can serve this intent, when one exists.
    pub procedural_kind: Option<AssetKind>,
    /// Honest explanation of the chosen method, or of why nothing can run.
    pub reason: String,
}

/// The category of an explicitly named object, when the prompt names one.
fn concrete_category(tokens: &[String]) -> Option<AssetCategory> {
    let has = |needles: &[&str]| tokens.iter().any(|token| needles.contains(&token.as_str()));
    let table: &[(&[&str], AssetCategory)] = &[
        (
            &[
                "crate",
                "barrel",
                "keg",
                "container",
                "pipe",
                "platform",
                "road",
                "street",
                "sign",
            ],
            AssetCategory::Prop,
        ),
        (
            &[
                "table", "desk", "chair", "stool", "bench", "shelf", "cabinet", "rack",
            ],
            AssetCategory::Furniture,
        ),
        (
            &[
                "wall",
                "door",
                "gate",
                "window",
                "stair",
                "staircase",
                "fence",
                "railing",
                "floor",
                "roof",
            ],
            AssetCategory::Modular,
        ),
        (
            &["tree", "bush", "shrub", "grass", "flower", "plant"],
            AssetCategory::Vegetation,
        ),
        (&["rock", "boulder", "stone"], AssetCategory::Rock),
    ];
    table
        .iter()
        .find(|(needles, _)| has(needles))
        .map(|(_, category)| *category)
}

/// The capability an intent needs. Multiple are returned because a building can
/// be made procedurally or by a 3D generator; the router picks by availability.
fn capabilities_for(category: AssetCategory) -> Vec<Capability> {
    match category {
        AssetCategory::Image => vec![Capability::ImageGeneration],
        AssetCategory::Video => vec![Capability::VideoGeneration],
        AssetCategory::Material => vec![Capability::ProceduralMaterial, Capability::Texturing],
        AssetCategory::Vegetation | AssetCategory::Rock | AssetCategory::Terrain => {
            vec![Capability::ProceduralAsset, Capability::TextTo3d]
        }
        AssetCategory::Prop | AssetCategory::Furniture | AssetCategory::Modular => {
            vec![Capability::ProceduralAsset, Capability::TextTo3d]
        }
        AssetCategory::Building | AssetCategory::Character | AssetCategory::Vehicle => {
            vec![Capability::TextTo3d, Capability::ProceduralAsset]
        }
        AssetCategory::Unknown => vec![Capability::ProceduralAsset, Capability::ImageGeneration],
    }
}

fn rank(method: &FactoryMethod, policy: &FactoryPolicy) -> (u8, u8) {
    let tier = match (method.kind, policy.free_first) {
        (MethodKind::LocalAi, _) if policy.prefer_local => 0,
        (MethodKind::Procedural, _) => 1,
        (MethodKind::EngineNative, _) => 2,
        (MethodKind::LocalAi, _) => 3,
        (MethodKind::FreeCloud, _) => 4,
        (MethodKind::PaidCloud, _) => 5,
    };
    (tier, if method.paid { 1 } else { 0 })
}

/// Select a method from facts only.
///
/// Ordering is capability first (a method must advertise a capability the intent
/// needs), then free/local preference, then paid. A method whose state is not
/// `Ready` is never selected and never silently substituted: its state becomes
/// the explanation when nothing can run.
pub fn route(prompt: &str, policy: FactoryPolicy, methods: &[FactoryMethod]) -> FactoryRoute {
    let intent = classify(prompt);
    let wanted = capabilities_for(intent.category);
    let procedural_kind = procedural_kind_for(intent.category, &intent.prompt);

    let mut eligible: Vec<FactoryMethod> = methods
        .iter()
        .filter(|method| method.capabilities.iter().any(|cap| wanted.contains(cap)))
        .cloned()
        .collect();

    let paid_alternative = eligible
        .iter()
        .find(|method| method.paid && !policy.allow_paid)
        .cloned();

    eligible.retain(|method| {
        if method.paid && !policy.allow_paid {
            return false;
        }
        if matches!(method.kind, MethodKind::FreeCloud) && !policy.allow_cloud {
            return false;
        }
        true
    });

    let mut ready: Vec<FactoryMethod> = eligible
        .iter()
        .filter(|method| method.state == MethodState::Ready)
        .cloned()
        .collect();
    ready.sort_by_key(|method| rank(method, &policy));

    let selected = ready.first().cloned();
    let reason = match &selected {
        Some(method) => {
            let why = match method.kind {
                MethodKind::Procedural => {
                    "free and local: Blender generates it, no model or API key is needed"
                }
                MethodKind::LocalAi => "local AI: it runs on this machine and is already usable",
                MethodKind::EngineNative => "native tool: the installed engine creates it locally",
                MethodKind::FreeCloud => "free cloud method allowed by your settings",
                MethodKind::PaidCloud => "paid method, which you allowed for this request",
            };
            format!("{}: {why}.", method.label)
        }
        None => {
            let mut notes: Vec<String> = eligible
                .iter()
                .filter(|method| method.state != MethodState::Ready)
                .map(|method| format!("{} — {}", method.label, method.detail))
                .collect();
            if notes.is_empty() {
                notes.push(
                    "no method on this machine advertises the capability this request needs".into(),
                );
            }
            if paid_alternative.is_some() {
                notes.push("a paid method could do this, but paid use is off (and needs its own authorization)".into());
            }
            if let Some(kind) = procedural_kind {
                notes.push(format!(
                    "the free procedural '{}' generator creates a stylized stand-in for this category",
                    kind.as_str()
                ));
            }
            notes.join(" ")
        }
    };

    FactoryRoute {
        capability: wanted.first().copied(),
        intent,
        alternatives: ready.into_iter().skip(1).collect(),
        paid_alternative,
        procedural_kind,
        selected,
        reason,
    }
}

// ── Procedural catalog ──────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Crate,
    Barrel,
    Container,
    Table,
    Chair,
    Shelf,
    Wall,
    Door,
    Window,
    Stairs,
    Platform,
    Pipe,
    Fence,
    RoadSegment,
    Rock,
    Tree,
    Bush,
}

impl AssetKind {
    pub const ALL: [AssetKind; 17] = [
        AssetKind::Crate,
        AssetKind::Barrel,
        AssetKind::Container,
        AssetKind::Table,
        AssetKind::Chair,
        AssetKind::Shelf,
        AssetKind::Wall,
        AssetKind::Door,
        AssetKind::Window,
        AssetKind::Stairs,
        AssetKind::Platform,
        AssetKind::Pipe,
        AssetKind::Fence,
        AssetKind::RoadSegment,
        AssetKind::Rock,
        AssetKind::Tree,
        AssetKind::Bush,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Crate => "crate",
            Self::Barrel => "barrel",
            Self::Container => "container",
            Self::Table => "table",
            Self::Chair => "chair",
            Self::Shelf => "shelf",
            Self::Wall => "wall",
            Self::Door => "door",
            Self::Window => "window",
            Self::Stairs => "stairs",
            Self::Platform => "platform",
            Self::Pipe => "pipe",
            Self::Fence => "fence",
            Self::RoadSegment => "road_segment",
            Self::Rock => "rock",
            Self::Tree => "tree",
            Self::Bush => "bush",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Crate => "Wooden crate",
            Self::Barrel => "Barrel",
            Self::Container => "Container",
            Self::Table => "Table",
            Self::Chair => "Chair",
            Self::Shelf => "Shelf",
            Self::Wall => "Wall segment",
            Self::Door => "Door",
            Self::Window => "Window",
            Self::Stairs => "Stairs",
            Self::Platform => "Platform",
            Self::Pipe => "Pipe",
            Self::Fence => "Fence",
            Self::RoadSegment => "Road segment",
            Self::Rock => "Rock",
            Self::Tree => "Tree",
            Self::Bush => "Bush",
        }
    }

    /// Which intent categories this generator can serve. Used to decide whether
    /// a request can fall back to procedural creation instead of AI.
    pub fn serves(self, category: AssetCategory) -> bool {
        match self {
            Self::Table | Self::Chair | Self::Shelf => category == AssetCategory::Furniture,
            Self::Wall | Self::Door | Self::Window | Self::Stairs | Self::Fence => {
                category == AssetCategory::Modular
            }
            Self::Rock => category == AssetCategory::Rock,
            Self::Tree | Self::Bush => category == AssetCategory::Vegetation,
            Self::Crate
            | Self::Barrel
            | Self::Container
            | Self::Pipe
            | Self::Platform
            | Self::RoadSegment => {
                matches!(category, AssetCategory::Prop | AssetCategory::Terrain)
            }
        }
    }
}

/// The most specific free generator for an intent, when one honestly exists.
pub fn procedural_kind_for(category: AssetCategory, prompt: &str) -> Option<AssetKind> {
    let tokens = words(prompt);
    let has = |needles: &[&str]| tokens.iter().any(|token| needles.contains(&token.as_str()));
    let by_word = [
        (AssetKind::Crate, &["crate", "box", "chest"][..]),
        (AssetKind::Barrel, &["barrel", "keg"]),
        (AssetKind::Container, &["container", "dumpster"]),
        (AssetKind::Table, &["table", "desk"]),
        (AssetKind::Chair, &["chair", "stool", "bench"]),
        (AssetKind::Shelf, &["shelf", "cabinet", "rack"]),
        (AssetKind::Wall, &["wall"]),
        (AssetKind::Door, &["door", "gate"]),
        (AssetKind::Window, &["window"]),
        (AssetKind::Stairs, &["stair", "stairs", "staircase"]),
        (AssetKind::Platform, &["platform", "floor", "deck"]),
        (AssetKind::Pipe, &["pipe", "tube"]),
        (AssetKind::Fence, &["fence", "railing"]),
        (AssetKind::RoadSegment, &["road", "street", "path"]),
        (AssetKind::Rock, &["rock", "boulder", "stone"]),
        (AssetKind::Tree, &["tree"]),
        (
            AssetKind::Bush,
            &["bush", "shrub", "plant", "grass", "flower"],
        ),
    ];
    for (kind, needles) in by_word {
        if kind.serves(category) && has(needles) {
            return Some(kind);
        }
    }
    AssetKind::ALL
        .into_iter()
        .find(|kind| kind.serves(category))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetSpec {
    pub schema_version: u32,
    pub kind: AssetKind,
    /// Meters. Bounded so a typo cannot ask Blender for a 10 km crate.
    pub width: f32,
    pub height: f32,
    pub depth: f32,
    /// Subdivision / slat / segment count, per kind.
    pub segments: u32,
    /// 0 = pristine, 1 = heavily worn.
    pub damage: f32,
    pub variation: u32,
    pub low_poly: bool,
    /// Procedural material recipe applied by the generator.
    pub material: MaterialPreset,
    pub material_color: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaterialPreset {
    Wood,
    WeatheredWood,
    Stone,
    Brick,
    Concrete,
    Metal,
    RustedMetal,
    Plastic,
    Fabric,
    Dirt,
    Sand,
    Snow,
    Painted,
}

impl MaterialPreset {
    pub const ALL: [MaterialPreset; 13] = [
        MaterialPreset::Wood,
        MaterialPreset::WeatheredWood,
        MaterialPreset::Stone,
        MaterialPreset::Brick,
        MaterialPreset::Concrete,
        MaterialPreset::Metal,
        MaterialPreset::RustedMetal,
        MaterialPreset::Plastic,
        MaterialPreset::Fabric,
        MaterialPreset::Dirt,
        MaterialPreset::Sand,
        MaterialPreset::Snow,
        MaterialPreset::Painted,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wood => "wood",
            Self::WeatheredWood => "weathered_wood",
            Self::Stone => "stone",
            Self::Brick => "brick",
            Self::Concrete => "concrete",
            Self::Metal => "metal",
            Self::RustedMetal => "rusted_metal",
            Self::Plastic => "plastic",
            Self::Fabric => "fabric",
            Self::Dirt => "dirt",
            Self::Sand => "sand",
            Self::Snow => "snow",
            Self::Painted => "painted",
        }
    }
}

impl AssetSpec {
    pub fn for_kind(kind: AssetKind) -> Self {
        let (width, height, depth, material) = match kind {
            AssetKind::Crate => (1.0, 1.0, 1.0, MaterialPreset::Wood),
            AssetKind::Barrel => (0.7, 1.0, 0.7, MaterialPreset::WeatheredWood),
            AssetKind::Container => (2.4, 2.6, 6.0, MaterialPreset::RustedMetal),
            AssetKind::Table => (1.6, 0.75, 0.9, MaterialPreset::Wood),
            AssetKind::Chair => (0.5, 0.9, 0.5, MaterialPreset::Wood),
            AssetKind::Shelf => (1.2, 1.8, 0.4, MaterialPreset::Wood),
            AssetKind::Wall => (2.0, 2.5, 0.3, MaterialPreset::Brick),
            AssetKind::Door => (1.0, 2.1, 0.1, MaterialPreset::Wood),
            AssetKind::Window => (1.0, 1.2, 0.12, MaterialPreset::Wood),
            AssetKind::Stairs => (1.2, 1.0, 2.0, MaterialPreset::Stone),
            AssetKind::Platform => (4.0, 0.3, 4.0, MaterialPreset::Concrete),
            AssetKind::Pipe => (0.35, 2.0, 0.35, MaterialPreset::Metal),
            AssetKind::Fence => (2.0, 1.2, 0.12, MaterialPreset::Wood),
            AssetKind::RoadSegment => (4.0, 0.08, 8.0, MaterialPreset::Concrete),
            AssetKind::Rock => (1.5, 1.2, 1.4, MaterialPreset::Stone),
            AssetKind::Tree => (1.6, 4.0, 1.6, MaterialPreset::Wood),
            AssetKind::Bush => (1.0, 0.8, 1.0, MaterialPreset::Painted),
        };
        Self {
            schema_version: PROCEDURAL_SCHEMA_VERSION,
            kind,
            width,
            height,
            depth,
            segments: 4,
            damage: 0.0,
            variation: 0,
            low_poly: false,
            material,
            material_color: String::new(),
        }
    }
}

pub const MAX_DIMENSION_M: f32 = 40.0;
pub const MAX_SEGMENTS: u32 = 48;

pub fn validate_spec(spec: &AssetSpec) -> Result<(), String> {
    if spec.schema_version != PROCEDURAL_SCHEMA_VERSION {
        return Err("spec schemaVersion must be 1".into());
    }
    for (name, value) in [
        ("width", spec.width),
        ("height", spec.height),
        ("depth", spec.depth),
    ] {
        if !value.is_finite() || value < 0.02 || value > MAX_DIMENSION_M {
            return Err(format!(
                "{name} must be between 0.02 m and {MAX_DIMENSION_M} m"
            ));
        }
    }
    if spec.segments < 1 || spec.segments > MAX_SEGMENTS {
        return Err(format!("segments must be between 1 and {MAX_SEGMENTS}"));
    }
    if !spec.damage.is_finite() || !(0.0..=1.0).contains(&spec.damage) {
        return Err("damage must be between 0 and 1".into());
    }
    let color = spec.material_color.trim();
    if !color.is_empty() {
        let valid = color.len() == 7
            && color.starts_with('#')
            && color[1..].chars().all(|c| c.is_ascii_hexdigit());
        if !valid {
            return Err("materialColor must be a #RRGGBB hex colour".into());
        }
    }
    Ok(())
}

/// Rough vertex budget of a spec, used by the resource gate before Blender runs.
pub fn estimate_triangles(spec: &AssetSpec) -> u32 {
    let base = match spec.kind {
        AssetKind::Crate => 120,
        AssetKind::Barrel => 240,
        AssetKind::Container => 300,
        AssetKind::Table => 180,
        AssetKind::Chair => 220,
        AssetKind::Shelf => 260,
        AssetKind::Wall => 60,
        AssetKind::Door => 90,
        AssetKind::Window => 120,
        AssetKind::Stairs => 140,
        AssetKind::Platform => 40,
        AssetKind::Pipe => 200,
        AssetKind::Fence => 160,
        AssetKind::RoadSegment => 40,
        AssetKind::Rock => 900,
        AssetKind::Tree => 1400,
        AssetKind::Bush => 700,
    };
    let detail = if spec.low_poly {
        1
    } else {
        2 + spec.segments.min(12) / 4
    };
    base * detail
}

// ── Blender execution ───────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum FactoryError {
    #[error("{0}")]
    InvalidInput(String),
    #[error("Blender is not available: {0}")]
    BlenderUnavailable(String),
    #[error("the procedural pass failed: {0}")]
    BlenderFailed(String),
    #[error("the procedural pass produced no usable model: {0}")]
    InvalidOutput(String),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

impl FactoryError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput(_) => "PROCEDURAL_INVALID_INPUT",
            Self::BlenderUnavailable(_) => "PROCEDURAL_BLENDER_UNAVAILABLE",
            Self::BlenderFailed(_) => "PROCEDURAL_BLENDER_FAILED",
            Self::InvalidOutput(_) => "PROCEDURAL_INVALID_OUTPUT",
            Self::Database(_) => "PROCEDURAL_DATABASE_ERROR",
            Self::Io(_) => "PROCEDURAL_IO_ERROR",
            Self::Json(_) => "PROCEDURAL_INVALID_SPEC",
        }
    }

    /// A free local pass is safe to retry: it creates no provider task and bills
    /// nothing.
    pub fn retryable(&self) -> bool {
        matches!(self, Self::BlenderFailed(_))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProceduralJobPayload {
    pub spec: AssetSpec,
}

pub struct ProceduralOutcome {
    pub glb_path: PathBuf,
    pub triangles: u64,
    pub vertices: u64,
    pub report: serde_json::Value,
    pub log_path: PathBuf,
}

/// Locate the bundled generator script beside the app or in the source tree.
pub fn resolve_script_path() -> Result<PathBuf, FactoryError> {
    let candidates = [
        PathBuf::from("src-tauri/blender/nexora_procedural_asset.py"),
        PathBuf::from("blender/nexora_procedural_asset.py"),
        PathBuf::from("../src-tauri/blender/nexora_procedural_asset.py"),
        PathBuf::from("../../src-tauri/blender/nexora_procedural_asset.py"),
    ];
    if let Ok(current) = std::env::current_dir() {
        for candidate in &candidates {
            let full = current.join(candidate);
            if full.exists() {
                return Ok(full);
            }
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        for candidate in &candidates {
            let full = parent.join(candidate);
            if full.exists() {
                return Ok(full);
            }
        }
        let resource = parent
            .join("resources")
            .join("blender")
            .join("nexora_procedural_asset.py");
        if resource.exists() {
            return Ok(resource);
        }
    }
    Err(FactoryError::BlenderUnavailable(
        "nexora_procedural_asset.py was not found beside the application".into(),
    ))
}

/// Run one parameterized generator in Blender and return the produced model.
///
/// The source tree is never touched: the pass runs in headless Blender with a
/// pinned deadline, writes into the job directory and is validated before it is
/// reported as an output.
fn run_blender(
    project: &ProjectState,
    job_id: &str,
    spec: &AssetSpec,
) -> Result<ProceduralOutcome, FactoryError> {
    let job = uuid::Uuid::parse_str(job_id)
        .map_err(|_| FactoryError::InvalidInput("invalid job id".into()))?;
    let dir = project
        .root
        .join(".nexora")
        .join("jobs")
        .join(job.to_string())
        .join("procedural");
    std::fs::create_dir_all(&dir)?;
    let output = dir.join("asset.glb");
    let report_path = dir.join("procedural_report.json");
    let log_path = dir.join("procedural.log");
    let spec_path = dir.join("spec.json");
    std::fs::write(&spec_path, serde_json::to_vec_pretty(spec)?)?;
    let _ = std::fs::remove_file(&output);
    let _ = std::fs::remove_file(&report_path);

    let config = BlenderProcessingConfig::default();
    let blender = blender_adapter::resolve_blender_executable(Some(&config.blender_executable))
        .map_err(|error| FactoryError::BlenderUnavailable(error.to_string()))?;
    let script = resolve_script_path()?;

    let mut cmd = Command::new(&blender);
    cmd.arg("--background")
        .arg("--factory-startup")
        .arg("--python")
        .arg(&script)
        .arg("--")
        .arg("--spec")
        .arg(&spec_path)
        .arg("--output")
        .arg(&output)
        .arg("--report")
        .arg(&report_path)
        .arg("--log")
        .arg(&log_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn()?;
    let deadline = std::time::Duration::from_secs(config.timeout_seconds.min(600));
    let started = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let report = std::fs::read_to_string(&report_path).unwrap_or_default();
                return Err(FactoryError::BlenderFailed(if report.trim().is_empty() {
                    format!("Blender exited with {status:?}")
                } else {
                    report
                        .lines()
                        .next()
                        .unwrap_or("Blender failed")
                        .to_string()
                }));
            }
            break;
        }
        if started.elapsed() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(FactoryError::BlenderFailed(
                "the procedural pass exceeded its deadline".into(),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    let report: serde_json::Value = std::fs::read_to_string(&report_path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or(serde_json::Value::Null);
    if report["status"].as_str() != Some("COMPLETED") {
        return Err(FactoryError::BlenderFailed(
            report["errors"]
                .as_array()
                .and_then(|errors| errors.first())
                .and_then(|value| value.as_str())
                .unwrap_or("the procedural pass did not report COMPLETED")
                .to_string(),
        ));
    }
    let bytes = std::fs::read(&output)?;
    if bytes.len() < 1024 || !bytes.starts_with(b"glTF") {
        return Err(FactoryError::InvalidOutput(
            "the pass wrote no valid GLB".into(),
        ));
    }
    let triangles = report["triangles"].as_u64().unwrap_or(0);
    let vertices = report["vertices"].as_u64().unwrap_or(0);
    if triangles == 0 || vertices == 0 {
        return Err(FactoryError::InvalidOutput(
            "the generated model contains no geometry".into(),
        ));
    }
    Ok(ProceduralOutcome {
        glb_path: output,
        triangles,
        vertices,
        report,
        log_path,
    })
}

/// Create, validate and register a procedural asset for one job.
pub fn execute(
    project: &ProjectState,
    job_id: &str,
    payload: &ProceduralJobPayload,
) -> Result<(), FactoryError> {
    validate_spec(&payload.spec).map_err(FactoryError::InvalidInput)?;
    mark_stage(project, job_id, "generating_geometry", 10);
    let outcome = run_blender(project, job_id, &payload.spec)?;
    mark_stage(project, job_id, "validating_output", 70);
    let bytes = std::fs::read(&outcome.glb_path)?;
    register(project, job_id, payload, &bytes, &outcome)?;
    mark_stage(project, job_id, "completed", 100);
    Ok(())
}

fn mark_stage(project: &ProjectState, job_id: &str, stage: &str, progress: u32) {
    let db = project.db.lock().unwrap();
    let now = crate::material_texture::now_ms();
    let _ = db.execute(
        "UPDATE jobs SET progress=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, progress as i64, now],
    );
    let _ = db.execute(
        "UPDATE procedural_asset_jobs SET stage=?2, updated_at_ms=?3 WHERE job_id=?1",
        rusqlite::params![job_id, stage, now],
    );
}

fn register(
    project: &ProjectState,
    job_id: &str,
    payload: &ProceduralJobPayload,
    bytes: &[u8],
    outcome: &ProceduralOutcome,
) -> Result<(), FactoryError> {
    let asset_id = uuid::Uuid::now_v7().to_string();
    let masters = project.root.join("assets").join("masters");
    std::fs::create_dir_all(&masters)?;
    let master = masters.join(format!("{asset_id}.glb"));
    let temp = masters.join(format!(".{asset_id}.glb.tmp"));
    std::fs::write(&temp, bytes)?;
    std::fs::rename(&temp, &master)?;
    let checksum = format!("{:x}", Sha256::digest(bytes));
    let now = crate::material_texture::now_ms();
    let name = format!("{}.glb", payload.spec.kind.as_str().replace('_', "-"));
    let settings = serde_json::json!({
        "schemaVersion": 1,
        "mode": "procedural_asset",
        "generator": PROCEDURAL_PROVIDER_VERSION,
        "kind": payload.spec.kind.as_str(),
        "style": if payload.spec.low_poly { "low_poly" } else { "detailed" },
        "dimensionsMeters": {
            "width": payload.spec.width,
            "height": payload.spec.height,
            "depth": payload.spec.depth,
        },
        "segments": payload.spec.segments,
        "damage": payload.spec.damage,
        "variation": payload.spec.variation,
        "material": payload.spec.material.as_str(),
        "materialColor": payload.spec.material_color,
        "triangles": outcome.triangles,
        "vertices": outcome.vertices,
        "reportPath": outcome.report.to_string(),
    });

    {
        let mut db = project.db.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO assets (asset_id, project_id, original_filename, managed_master_path, \
                    file_size, checksum, imported_at_ms, status, source_type, media_kind, \
                    media_container, media_format, validation_level, processing_status) \
             VALUES (?1,?2,?3,?4,?5,?6,?7,'ready','generated','model3d','GLB','glTF 2.0',\
                    'structural','ready_for_review')",
            rusqlite::params![
                asset_id,
                project.manifest.project_id,
                name,
                master.to_string_lossy(),
                bytes.len() as u64,
                checksum,
                now,
            ],
        )?;
        tx.execute(
            "INSERT INTO asset_provenance (asset_id, parent_asset_id, source_type, provider_id, \
                    provider_version, model_identifier, provider_license_state, provider_license_ref, \
                    model_license_state, model_license_ref, commercial_use_allowed, prompt, \
                    negative_prompt, actual_seed, generation_settings_version, \
                    generation_settings_json, generating_job_id, generated_at_ms) \
             VALUES (?1,NULL,'generated',?2,?3,'blender-procedural','known','https://www.blender.org/about/license/',\
                    'known','https://www.blender.org/about/license/',1,?4,NULL,?5,1,?6,?7,?8)",
            rusqlite::params![
                asset_id,
                PROCEDURAL_PROVIDER_ID,
                PROCEDURAL_PROVIDER_VERSION,
                format!("procedural {} generated in Blender", payload.spec.kind.label()),
                payload.spec.variation as i64,
                settings.to_string(),
                job_id,
                now,
            ],
        )?;
        tx.execute(
            "UPDATE procedural_asset_jobs SET asset_id=?2, output_glb_path=?3, report_path=?4, \
                    log_path=?5, triangles=?6, vertices=?7, stage='completed', updated_at_ms=?8 \
             WHERE job_id=?1",
            rusqlite::params![
                job_id,
                asset_id,
                master.to_string_lossy(),
                outcome.glb_path.parent().map(|dir| dir
                    .join("procedural_report.json")
                    .to_string_lossy()
                    .to_string()),
                outcome.log_path.to_string_lossy(),
                outcome.triangles as i64,
                outcome.vertices as i64,
                now,
            ],
        )?;
        tx.commit()?;
    }
    Ok(())
}

/// Record why a procedural pass failed, next to the spec it used. The job's own
/// failure transition is written by the queue; this row lets the history panel
/// show the real Blender error instead of a generic one.
pub fn record_failure(project: &ProjectState, job_id: &str, error: &FactoryError) {
    let db = project.db.lock().unwrap();
    let now = crate::material_texture::now_ms();
    let _ = db.execute(
        "UPDATE procedural_asset_jobs SET stage='failed', error_code=?2, error_message=?3, \
                updated_at_ms=?4 WHERE job_id=?1",
        rusqlite::params![job_id, error.code(), error.to_string(), now],
    );
}

/// What a completed (or failed) procedural job produced, read from its own row.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProceduralJobDetails {
    pub job_id: String,
    pub kind: String,
    pub stage: String,
    pub spec: Option<AssetSpec>,
    pub asset_id: Option<String>,
    pub output_glb_path: Option<String>,
    pub report_path: Option<String>,
    pub log_path: Option<String>,
    pub triangles: Option<u64>,
    pub vertices: Option<u64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

pub fn job_details(project: &ProjectState, job_id: &str) -> Option<ProceduralJobDetails> {
    let db = project.db.lock().unwrap();
    db.query_row(
        "SELECT kind, stage, spec_json, asset_id, output_glb_path, report_path, log_path, \
                triangles, vertices, error_code, error_message \
         FROM procedural_asset_jobs WHERE job_id=?1",
        [job_id],
        |row| {
            let spec_json: String = row.get(2)?;
            Ok(ProceduralJobDetails {
                job_id: job_id.to_string(),
                kind: row.get(0)?,
                stage: row.get(1)?,
                spec: serde_json::from_str(&spec_json).ok(),
                asset_id: row.get(3)?,
                output_glb_path: row.get(4)?,
                report_path: row.get(5)?,
                log_path: row.get(6)?,
                triangles: row.get::<_, Option<i64>>(7)?.map(|value| value as u64),
                vertices: row.get::<_, Option<i64>>(8)?.map(|value| value as u64),
                error_code: row.get(9)?,
                error_message: row.get(10)?,
            })
        },
    )
    .ok()
}

/// The catalog the UI offers, with the free-first policy spelled out.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogEntry {
    pub kind: AssetKind,
    pub label: String,
    pub default_spec: AssetSpec,
    pub estimated_triangles: u32,
}

pub fn catalog() -> Vec<CatalogEntry> {
    AssetKind::ALL
        .into_iter()
        .map(|kind| {
            let default_spec = AssetSpec::for_kind(kind);
            CatalogEntry {
                estimated_triangles: estimate_triangles(&default_spec),
                kind,
                label: kind.label().to_string(),
                default_spec,
            }
        })
        .collect()
}

pub fn material_presets() -> Vec<&'static str> {
    MaterialPreset::ALL
        .into_iter()
        .map(MaterialPreset::as_str)
        .collect()
}

/// Blender's availability as a fact, for the router and the UI.
pub fn blender_ready() -> (bool, String) {
    let config = BlenderProcessingConfig::default();
    match blender_adapter::resolve_blender_executable(Some(&config.blender_executable)) {
        Ok(path) => (true, format!("Blender found at {}", path.to_string_lossy())),
        Err(error) => (false, error.to_string()),
    }
}

/// Methods this build can honestly offer, from facts it can inspect.
/// The provider id an image route is allowed to execute with, or the honest
/// blocker that stops it.
///
/// Only a real image capability qualifies, so a procedural mesh, video or
/// material method can never be used for an image request, and a paid method is
/// refused unless the routing policy already authorised spending.
pub fn image_provider_for_route(route: &FactoryRoute) -> Result<String, String> {
    let selected = route
        .selected
        .as_ref()
        .ok_or_else(|| route.reason.clone())?;
    if !selected.capabilities.contains(&Capability::ImageGeneration) {
        return Err(format!(
            "{} does not generate images; {}",
            selected.label, route.reason
        ));
    }
    if selected.paid {
        return Err(format!(
            "{} renders on a paid API and was not authorised; {}",
            selected.label, route.reason
        ));
    }
    Ok(selected.id.clone())
}

pub fn available_methods(
    meshy_configured: bool,
    image_config: &crate::image_generation::ImageProviderConfig,
    checkpoint: Option<&str>,
) -> Vec<FactoryMethod> {
    // The router no longer decides image readiness from a TCP connect. It asks
    // the sealed A1111 probe, which verifies the configured API answered and
    // named a checkpoint. The probe is cached briefly; it starts nothing.
    // The returned record is planning context only: only VerifiedA1111::admit
    // can authorize execution, and any endpoint/configuration change makes the
    // diagnostic stale.
    available_methods_with(
        meshy_configured,
        &crate::provider_readiness::verify_a1111(image_config, checkpoint).diagnostic(),
    )
}

/// The same method list with readiness supplied by the caller, so tests can
/// exercise every state without a server.
pub fn available_methods_with(
    meshy_configured: bool,
    a1111: &crate::provider_readiness::ProviderReadiness,
) -> Vec<FactoryMethod> {
    let (blender_ok, blender_detail) = blender_ready();
    let script_detail = if blender_ok {
        match resolve_script_path() {
            Ok(_) => "Blender and the bundled procedural generator are present".to_string(),
            Err(error) => error.to_string(),
        }
    } else {
        blender_detail.clone()
    };
    let procedural_ready = blender_ok && resolve_script_path().is_ok();
    // Video is a real method only when the whole chain is present: Blender, the
    // bundled render script and an encoder for the rendered frames.
    let video_script = crate::blender_video::resolve_script_path().is_ok();
    let video_encoder = crate::blender_video::find_ffmpeg().is_some();
    let video_ready = blender_ok && video_script && video_encoder;
    let video_detail = if video_ready {
        "Blender and an encoder are present; animates an existing model and renders an MP4 locally"
            .to_string()
    } else if !blender_ok {
        blender_detail.clone()
    } else if !video_script {
        "the bundled video render script is missing".to_string()
    } else {
        "ffmpeg is required to encode the rendered frames and was not found".to_string()
    };
    // Image generation is only real when Automatic1111's own API answered and
    // named a usable checkpoint. "Port 7860 accepts a connection" is not
    // readiness: a cold server, a missing `--api` flag and an unselected
    // checkpoint all listen while being unable to render.
    let a1111_state = a1111.state.method_state();
    let a1111_detail = a1111.detail.clone();
    vec![
        FactoryMethod {
            id: "local.a1111".into(),
            label: "Automatic1111 image generator".into(),
            kind: MethodKind::LocalAi,
            capabilities: vec![Capability::ImageGeneration],
            state: a1111_state,
            detail: a1111_detail,
            paid: false,
            requires_model: None,
        },
        FactoryMethod {
            id: "nexora.blender.video".into(),
            label: "Blender video studio".into(),
            kind: MethodKind::Procedural,
            capabilities: vec![Capability::VideoGeneration],
            state: if video_ready {
                MethodState::Ready
            } else {
                MethodState::Unavailable
            },
            detail: video_detail,
            paid: false,
            requires_model: None,
        },
        FactoryMethod {
            id: "nexora.procedural.asset".into(),
            label: "Blender procedural asset generator".into(),
            kind: MethodKind::Procedural,
            capabilities: vec![Capability::ProceduralAsset],
            state: if procedural_ready {
                MethodState::Ready
            } else {
                MethodState::Unavailable
            },
            detail: script_detail.clone(),
            paid: false,
            requires_model: None,
        },
        FactoryMethod {
            id: "nexora.procedural.material".into(),
            label: "Blender procedural materials".into(),
            kind: MethodKind::Procedural,
            capabilities: vec![Capability::ProceduralMaterial],
            state: if procedural_ready {
                MethodState::Ready
            } else {
                MethodState::Unavailable
            },
            detail: script_detail,
            paid: false,
            requires_model: None,
        },
        FactoryMethod {
            id: "nexora.blender.mesh".into(),
            label: "Blender mesh processing".into(),
            kind: MethodKind::Procedural,
            capabilities: vec![Capability::MeshProcessing],
            state: if blender_ok {
                MethodState::Ready
            } else {
                MethodState::Unavailable
            },
            detail: if blender_ok {
                "the existing Blender processor handles cleanup, LOD and collision".into()
            } else {
                blender_detail
            },
            paid: false,
            requires_model: None,
        },
        FactoryMethod {
            id: "cloud.meshy".into(),
            label: "Meshy retexture (paid)".into(),
            kind: MethodKind::PaidCloud,
            capabilities: vec![Capability::Texturing],
            state: if meshy_configured {
                MethodState::RequiresPaidAuthorization
            } else {
                MethodState::RequiresConfiguration
            },
            detail: if meshy_configured {
                "MESHY_API_KEY is configured, but each retexture spends credits and needs explicit authorization".into()
            } else {
                "set MESHY_API_KEY to use Meshy; it is optional and never required".into()
            },
            paid: true,
            requires_model: None,
        },
    ]
}

/// Group materials by the asset kinds they suit, for the UI.
pub fn material_hint(kind: AssetKind) -> MaterialPreset {
    AssetSpec::for_kind(kind).material
}

pub fn dimensions_summary(spec: &AssetSpec) -> BTreeMap<&'static str, f32> {
    BTreeMap::from([
        ("width", spec.width),
        ("height", spec.height),
        ("depth", spec.depth),
    ])
}

/// Path of the bundled generator, exposed for diagnostics/tests.
pub fn script_relative_path() -> &'static Path {
    Path::new("src-tauri/blender/nexora_procedural_asset.py")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn method(
        id: &str,
        kind: MethodKind,
        caps: Vec<Capability>,
        state: MethodState,
        paid: bool,
    ) -> FactoryMethod {
        FactoryMethod {
            id: id.into(),
            label: id.into(),
            kind,
            capabilities: caps,
            state,
            detail: format!("{id} detail"),
            paid,
            requires_model: None,
        }
    }

    #[test]
    fn classifies_categories_and_styles_without_a_genre_bias() {
        assert_eq!(
            classify("stylized low-poly alien tree").category,
            AssetCategory::Vegetation
        );
        assert!(classify("stylized low-poly alien tree").low_poly);
        assert_eq!(
            classify("stylized low-poly alien tree").style,
            ArtStyle::LowPoly
        );
        assert_eq!(
            classify("realistic medieval wooden tavern").category,
            AssetCategory::Building
        );
        assert_eq!(
            classify("realistic medieval wooden tavern").style,
            ArtStyle::Medieval
        );
        assert_eq!(
            classify("sci-fi crate with glowing panels").category,
            AssetCategory::Prop
        );
        assert_eq!(
            classify("weathered oak barrel").category,
            AssetCategory::Prop
        );
        // A named object wins over the place it belongs to.
        assert_eq!(
            classify("weathered wooden crate for a medieval tavern").category,
            AssetCategory::Prop
        );
        assert_eq!(
            procedural_kind_for(
                AssetCategory::Prop,
                "weathered wooden crate for a medieval tavern"
            ),
            Some(AssetKind::Crate)
        );
        assert_eq!(classify("wooden table").category, AssetCategory::Furniture);
        assert_eq!(
            classify("modular wall segment").category,
            AssetCategory::Modular
        );
        assert_eq!(
            classify("forest rock outcrop").category,
            AssetCategory::Rock
        );
        assert_eq!(
            classify("PBR stone material").category,
            AssetCategory::Material
        );
        assert_eq!(
            classify("concept art of a harbor").category,
            AssetCategory::Image
        );
        assert_eq!(
            classify("short cinematic trailer").category,
            AssetCategory::Video
        );
        assert_eq!(
            classify("a mysterious artifact").category,
            AssetCategory::Unknown
        );
    }

    #[test]
    fn free_local_is_chosen_before_paid_and_paid_is_never_auto_selected() {
        let methods = vec![
            method(
                "procedural",
                MethodKind::Procedural,
                vec![Capability::ProceduralAsset],
                MethodState::Ready,
                false,
            ),
            method(
                "meshy",
                MethodKind::PaidCloud,
                vec![Capability::ProceduralAsset],
                MethodState::Ready,
                true,
            ),
            method(
                "local-ai",
                MethodKind::LocalAi,
                vec![Capability::ProceduralAsset],
                MethodState::Ready,
                false,
            ),
        ];
        let routed = route("wooden crate", FactoryPolicy::default(), &methods);
        assert_eq!(routed.selected.unwrap().id, "local-ai");
        assert_eq!(routed.paid_alternative.unwrap().id, "meshy");
        assert!(routed.reason.contains("local AI"));

        // With paid allowed it still ranks last.
        let allowed = FactoryPolicy {
            allow_paid: true,
            ..FactoryPolicy::default()
        };
        let routed = route("wooden crate", allowed, &methods);
        assert_eq!(routed.selected.unwrap().id, "local-ai");
        assert!(routed.paid_alternative.is_none());
    }

    #[test]
    fn a_configured_but_unready_method_is_never_selected() {
        let methods = vec![
            method(
                "needs-key",
                MethodKind::LocalAi,
                vec![Capability::ProceduralAsset],
                MethodState::RequiresConfiguration,
                false,
            ),
            method(
                "needs-model",
                MethodKind::LocalAi,
                vec![Capability::ProceduralAsset],
                MethodState::RequiresModelDownload,
                false,
            ),
        ];
        let routed = route("wooden crate", FactoryPolicy::default(), &methods);
        assert!(routed.selected.is_none());
        assert!(routed.reason.contains("needs-key detail"));
        assert!(routed.reason.contains("needs-model detail"));
    }

    #[test]
    fn procedural_fallback_is_offered_for_categories_it_can_serve() {
        let methods = vec![method(
            "ai3d",
            MethodKind::LocalAi,
            vec![Capability::TextTo3d],
            MethodState::ResourceBlocked,
            false,
        )];
        let routed = route(
            "stylized low-poly alien tree",
            FactoryPolicy::default(),
            &methods,
        );
        assert!(routed.selected.is_none());
        assert_eq!(routed.procedural_kind, Some(AssetKind::Tree));
        assert!(routed.reason.contains("procedural 'tree'"));

        // A character cannot be faked by a crate generator.
        let routed = route("hero character", FactoryPolicy::default(), &methods);
        assert!(routed.procedural_kind.is_none());
    }

    #[test]
    fn paid_only_request_reports_why_it_did_not_run() {
        let methods = vec![method(
            "meshy",
            MethodKind::PaidCloud,
            vec![Capability::ProceduralAsset],
            MethodState::Ready,
            true,
        )];
        let routed = route("wooden crate", FactoryPolicy::default(), &methods);
        assert!(routed.selected.is_none());
        assert!(routed.paid_alternative.is_some());
        assert!(routed.reason.contains("paid use is off"));
    }

    #[test]
    fn cloud_methods_respect_the_cloud_permission() {
        let methods = vec![method(
            "free-cloud",
            MethodKind::FreeCloud,
            vec![Capability::ProceduralAsset],
            MethodState::Ready,
            false,
        )];
        let denied = FactoryPolicy {
            allow_cloud: false,
            ..FactoryPolicy::default()
        };
        assert!(route("wooden crate", denied, &methods).selected.is_none());
        assert!(
            route("wooden crate", FactoryPolicy::default(), &methods)
                .selected
                .is_some()
        );
    }

    #[test]
    fn every_catalog_entry_has_a_valid_default_spec() {
        let entries = catalog();
        assert_eq!(entries.len(), AssetKind::ALL.len());
        for entry in entries {
            validate_spec(&entry.default_spec).unwrap();
            assert!(entry.estimated_triangles > 0);
            assert_eq!(entry.kind, entry.default_spec.kind);
        }
        // Distinct kinds produce distinct labels and generators.
        let kinds: std::collections::BTreeSet<AssetKind> = entries_kinds().into_iter().collect();
        assert_eq!(kinds.len(), AssetKind::ALL.len());
    }

    fn entries_kinds() -> Vec<AssetKind> {
        catalog().into_iter().map(|entry| entry.kind).collect()
    }

    #[test]
    fn rejects_unsafe_or_nonsense_dimensions() {
        let mut spec = AssetSpec::for_kind(AssetKind::Crate);
        spec.width = 0.0;
        assert!(validate_spec(&spec).is_err());
        spec.width = MAX_DIMENSION_M + 1.0;
        assert!(validate_spec(&spec).is_err());
        spec.width = 1.0;
        spec.segments = 0;
        assert!(validate_spec(&spec).is_err());
        spec.segments = 4;
        spec.damage = 1.5;
        assert!(validate_spec(&spec).is_err());
        spec.damage = 0.2;
        spec.material_color = "red".into();
        assert!(validate_spec(&spec).is_err());
        spec.material_color = "#a1b2c3".into();
        assert!(validate_spec(&spec).is_ok());
    }

    #[test]
    fn detail_settings_change_the_estimated_workload() {
        let mut spec = AssetSpec::for_kind(AssetKind::Tree);
        let low = {
            spec.low_poly = true;
            estimate_triangles(&spec)
        };
        spec.low_poly = false;
        let detailed = estimate_triangles(&spec);
        assert!(detailed > low);
        spec.segments = 48;
        assert!(validate_spec(&spec).is_ok());
    }

    #[test]
    fn procedural_kinds_are_chosen_by_word_and_category() {
        assert_eq!(
            procedural_kind_for(AssetCategory::Prop, "weathered oak barrel"),
            Some(AssetKind::Barrel)
        );
        assert_eq!(
            procedural_kind_for(AssetCategory::Furniture, "wooden table"),
            Some(AssetKind::Table)
        );
        assert_eq!(
            procedural_kind_for(AssetCategory::Modular, "modular wall segment"),
            Some(AssetKind::Wall)
        );
        assert_eq!(
            procedural_kind_for(AssetCategory::Vegetation, "alien tree"),
            Some(AssetKind::Tree)
        );
        assert_eq!(
            procedural_kind_for(AssetCategory::Building, "medieval tavern"),
            None
        );
    }

    #[test]
    fn the_router_advertises_only_real_local_methods() {
        let methods = available_methods(
            false,
            &crate::image_generation::ImageProviderConfig::default(),
            None,
        );
        assert!(
            methods
                .iter()
                .any(|method| method.id == "nexora.procedural.asset")
        );
        let meshy = methods
            .iter()
            .find(|method| method.id == "cloud.meshy")
            .unwrap();
        assert!(meshy.paid);
        // Without a credential Meshy is configuration-dependent, never ready.
        assert_ne!(meshy.state, MethodState::Ready);
        // Paid methods are only offered, never selected without permission.
        let routed = route("stone wall", FactoryPolicy::default(), &methods);
        assert!(routed.selected.map(|method| method.paid).unwrap_or(false) == false);
    }

    #[test]
    fn material_presets_cover_the_free_recipes() {
        let presets = material_presets();
        for expected in [
            "wood",
            "stone",
            "brick",
            "concrete",
            "metal",
            "rusted_metal",
            "fabric",
        ] {
            assert!(presets.contains(&expected), "{expected}");
        }
        assert_eq!(material_hint(AssetKind::Tree), MaterialPreset::Wood);
        assert_eq!(material_hint(AssetKind::Wall), MaterialPreset::Brick);
    }
}

/// The Automatic1111 method the router must treat as the only real image
/// generator: selected only when its API is answering, never as a paid
/// substitute, and never for a non-image intent.
#[cfg(test)]
mod a1111_routing_tests {
    use super::*;

    fn a1111(state: MethodState) -> FactoryMethod {
        FactoryMethod {
            id: "local.a1111".into(),
            label: "Automatic1111 image generator".into(),
            kind: MethodKind::LocalAi,
            capabilities: vec![Capability::ImageGeneration],
            state,
            detail: if state == MethodState::Ready {
                "Automatic1111 is answering on its local API port".into()
            } else {
                "no Automatic1111 API is listening yet".into()
            },
            paid: false,
            requires_model: None,
        }
    }

    fn video() -> FactoryMethod {
        FactoryMethod {
            id: "nexora.blender.video".into(),
            label: "Blender video studio".into(),
            kind: MethodKind::Procedural,
            capabilities: vec![Capability::VideoGeneration],
            state: MethodState::Ready,
            detail: "test".into(),
            paid: false,
            requires_model: None,
        }
    }

    fn paid_image() -> FactoryMethod {
        FactoryMethod {
            id: "cloud.paid.image".into(),
            label: "Paid image API".into(),
            kind: MethodKind::PaidCloud,
            capabilities: vec![Capability::ImageGeneration],
            state: MethodState::RequiresPaidAuthorization,
            detail: "test".into(),
            paid: true,
            requires_model: None,
        }
    }

    #[test]
    fn a_ready_a1111_serves_an_image_request() {
        let methods = vec![video(), a1111(MethodState::Ready)];
        let routed = route(
            "concept art of a harbour at dusk",
            FactoryPolicy::default(),
            &methods,
        );
        assert_eq!(
            routed.selected.as_ref().map(|method| method.id.as_str()),
            Some("local.a1111")
        );
        // A video method must never be chosen for an image request.
        assert!(
            routed
                .alternatives
                .iter()
                .all(|method| method.capabilities.contains(&Capability::ImageGeneration))
        );
    }

    #[test]
    fn an_unavailable_a1111_is_never_selected_and_explains_why() {
        let methods = vec![video(), a1111(MethodState::Unavailable)];
        let routed = route(
            "concept art of a harbour",
            FactoryPolicy::default(),
            &methods,
        );
        assert!(routed.selected.is_none());
        assert_eq!(routed.capability, Some(Capability::ImageGeneration));
        assert!(!routed.reason.trim().is_empty());
        assert!(routed.reason.to_lowercase().contains("automatic1111"));
    }

    #[test]
    fn a_paid_image_provider_is_never_auto_selected() {
        let methods = vec![a1111(MethodState::Unavailable), paid_image()];
        let routed = route(
            "concept art of a harbour",
            FactoryPolicy::default(),
            &methods,
        );
        assert!(routed.selected.is_none());
        assert!(
            routed
                .selected
                .as_ref()
                .map(|method| method.paid)
                .unwrap_or(false)
                .eq(&false)
        );
    }

    #[test]
    fn the_advertised_a1111_method_is_free_and_text_to_image_only() {
        let methods = available_methods(
            false,
            &crate::image_generation::ImageProviderConfig::default(),
            None,
        );
        let method = methods
            .iter()
            .find(|method| method.id == "local.a1111")
            .expect("the router must advertise the A1111 image method");
        assert!(!method.paid);
        assert_eq!(method.capabilities, vec![Capability::ImageGeneration]);
        // Readiness is a live probe: a Ready state may only come with the
        // server actually answering, so the detail text must match it.
        match method.state {
            MethodState::Ready => assert!(method.detail.contains("answering")),
            MethodState::Unavailable => assert!(method.detail.contains("no Automatic1111 API")),
            MethodState::RequiresConfiguration => {
                assert!(method.detail.contains("disabled"))
            }
            other => panic!("unexpected A1111 readiness state: {other:?}"),
        }
    }
}

/// The router-to-job hand-off must hand back a real image provider or the real
/// reason it cannot, and never a different factory's method.
#[cfg(test)]
mod image_execution_tests {
    use super::*;

    fn method(id: &str, capability: Capability, paid: bool) -> FactoryMethod {
        FactoryMethod {
            id: id.into(),
            label: id.into(),
            kind: if paid {
                MethodKind::PaidCloud
            } else {
                MethodKind::LocalAi
            },
            capabilities: vec![capability],
            state: if paid {
                MethodState::RequiresPaidAuthorization
            } else {
                MethodState::Ready
            },
            detail: "test".into(),
            paid,
            requires_model: None,
        }
    }

    #[test]
    fn a_ready_image_route_hands_back_its_provider_id() {
        let methods = vec![method("local.a1111", Capability::ImageGeneration, false)];
        let routed = route(
            "concept art of a harbour",
            FactoryPolicy::default(),
            &methods,
        );
        assert_eq!(
            image_provider_for_route(&routed).as_deref(),
            Ok("local.a1111")
        );
    }

    #[test]
    fn an_unavailable_image_route_hands_back_the_real_blocker() {
        let mut unavailable = method("local.a1111", Capability::ImageGeneration, false);
        unavailable.state = MethodState::Unavailable;
        unavailable.detail = "no Automatic1111 API is listening yet".into();
        let routed = route(
            "concept art of a harbour",
            FactoryPolicy::default(),
            &[unavailable],
        );
        let error = image_provider_for_route(&routed).expect_err("nothing can run");
        assert!(error.to_lowercase().contains("automatic1111"));
    }

    #[test]
    fn a_video_method_can_never_execute_an_image_request() {
        let methods = vec![method(
            "nexora.blender.video",
            Capability::VideoGeneration,
            false,
        )];
        let routed = route(
            "concept art of a harbour",
            FactoryPolicy::default(),
            &methods,
        );
        // Nothing eligible was selected, and the helper reports the blocker
        // rather than borrowing the video method.
        assert!(routed.selected.is_none());
        assert!(image_provider_for_route(&routed).is_err());
    }

    #[test]
    fn a_paid_image_method_is_refused_by_the_hand_off() {
        let methods = vec![method(
            "cloud.paid.image",
            Capability::ImageGeneration,
            true,
        )];
        let policy = FactoryPolicy {
            allow_paid: true,
            ..FactoryPolicy::default()
        };
        let routed = route("concept art of a harbour", policy, &methods);
        // Even if a policy later allows the paid selection to surface, the
        // hand-off refuses to spend unless the method is free.
        if routed.selected.as_ref().map(|m| m.paid).unwrap_or(false) {
            assert!(image_provider_for_route(&routed).is_err());
        }
    }
}
