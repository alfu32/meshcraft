use std::collections::BTreeMap;

#[cfg(target_arch = "wasm32")]
const ICON_ATLAS_PNG: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/icons.32.png"));
const ICON_MAPPING_CSV: &str = include_str!("../../../assets/tool-icons/icons.mapping.csv");
include!(concat!(env!("OUT_DIR"), "/icon_dimensions.rs"));

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IconRegion {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

pub fn icon_regions() -> BTreeMap<&'static str, IconRegion> {
    parse_icon_regions(ICON_MAPPING_CSV)
}

#[cfg(target_arch = "wasm32")]
pub fn load_icon_atlas(context: &egui::Context) -> Option<egui::TextureHandle> {
    let rgba = image::load_from_memory(ICON_ATLAS_PNG).ok()?.to_rgba8();
    let (width, height) = rgba.dimensions();
    if width != ICON_ATLAS_WIDTH || height != ICON_ATLAS_HEIGHT {
        return None;
    }

    let pixels =
        egui::ColorImage::from_rgba_unmultiplied([width as usize, height as usize], rgba.as_raw());
    Some(context.load_texture(
        "legacy-tool-icon-atlas",
        pixels,
        egui::TextureOptions::NEAREST,
    ))
}

/// Minimal embedded controls used by gpui-component; no runtime asset downloads.
#[cfg(not(target_arch = "wasm32"))]
pub struct ComponentAssets;

#[cfg(not(target_arch = "wasm32"))]
impl gpui::AssetSource for ComponentAssets {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        let bytes: &'static [u8] = match path {
            "branding/meshcraft.png" => include_bytes!("../../../assets/branding/meshcraft-64.png"),
            "branding/buymeacoffee-qr.png" => {
                include_bytes!("../../../assets/branding/buymeacoffee-qr.png")
            }
            "icons/check.svg" => include_bytes!("../../../assets/gpui/check.svg"),
            "icons/chevron-down.svg" => include_bytes!("../../../assets/gpui/chevron-down.svg"),
            "icons/chevron-up.svg" => include_bytes!("../../../assets/gpui/chevron-up.svg"),
            "icons/chevron-left.svg" => include_bytes!("../../../assets/gpui/chevron-left.svg"),
            "icons/chevron-right.svg" => include_bytes!("../../../assets/gpui/chevron-right.svg"),
            "icons/chevrons-up-down.svg" => {
                include_bytes!("../../../assets/gpui/chevrons-up-down.svg")
            }
            "icons/close.svg" => include_bytes!("../../../assets/gpui/close.svg"),
            "icons/home.svg" => include_bytes!("../../../assets/gpui/home.svg"),
            "icons/import.svg" => include_bytes!("../../../assets/gpui/import.svg"),
            "icons/search.svg" => include_bytes!("../../../assets/gpui/search.svg"),
            "icons/window-close.svg" => include_bytes!("../../../assets/gpui/close.svg"),
            "icons/window-minimize.svg" => {
                include_bytes!("../../../assets/gpui/window-minimize.svg")
            }
            "icons/window-maximize.svg" => {
                include_bytes!("../../../assets/gpui/window-maximize.svg")
            }
            "icons/window-restore.svg" => include_bytes!("../../../assets/gpui/window-restore.svg"),
            _ => return Ok(None),
        };
        Ok(Some(std::borrow::Cow::Borrowed(bytes)))
    }
    fn list(&self, path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok([
            "branding/meshcraft.png",
            "branding/buymeacoffee-qr.png",
            "icons/check.svg",
            "icons/home.svg",
            "icons/import.svg",
            "icons/chevron-down.svg",
            "icons/chevron-up.svg",
            "icons/chevron-left.svg",
            "icons/chevron-right.svg",
            "icons/chevrons-up-down.svg",
            "icons/close.svg",
            "icons/search.svg",
            "icons/window-close.svg",
            "icons/window-minimize.svg",
            "icons/window-maximize.svg",
            "icons/window-restore.svg",
        ]
        .into_iter()
        .filter(|p| p.starts_with(path))
        .map(Into::into)
        .collect())
    }
}

/// GPUI RenderImage expects premultiplied BGRA. PNG decodes to straight RGBA.
#[cfg(not(target_arch = "wasm32"))]
fn premultiplied_bgra(image: &mut image::RgbaImage) {
    for pixel in image.pixels_mut() {
        let [r, g, b, a] = pixel.0;
        pixel.0 = [
            ((u16::from(b) * u16::from(a)) / 255) as u8,
            ((u16::from(g) * u16::from(a)) / 255) as u8,
            ((u16::from(r) * u16::from(a)) / 255) as u8,
            a,
        ];
    }
}

/// Decode a PNG into an image GPUI can draw; None if the bytes are not a valid image.
#[cfg(not(target_arch = "wasm32"))]
pub fn gpui_png(bytes: &[u8]) -> Option<std::sync::Arc<gpui::RenderImage>> {
    let mut image = image::load_from_memory(bytes).ok()?.to_rgba8();
    premultiplied_bgra(&mut image);
    Some(std::sync::Arc::new(gpui::RenderImage::new(vec![
        image::Frame::new(image),
    ])))
}

/// Decode and crop the generated high-DPI atlas once, never on a UI redraw.
#[cfg(not(target_arch = "wasm32"))]
pub fn gpui_icon(name: &str) -> Option<std::sync::Arc<gpui::RenderImage>> {
    use std::sync::{Arc, OnceLock};
    static ICONS: OnceLock<BTreeMap<&'static str, Arc<gpui::RenderImage>>> = OnceLock::new();
    ICONS
        .get_or_init(|| {
            let atlas =
                image::load_from_memory(include_bytes!(concat!(env!("OUT_DIR"), "/icons.64.png")))
                    .expect("generated icon atlas")
                    .to_rgba8();
            icon_regions()
                .into_iter()
                .map(|(name, r)| {
                    let mut tile = image::imageops::crop_imm(
                        &atlas,
                        r.x * 2,
                        r.y * 2,
                        r.width * 2,
                        r.height * 2,
                    )
                    .to_image();
                    premultiplied_bgra(&mut tile);
                    (
                        name,
                        Arc::new(gpui::RenderImage::new(vec![image::Frame::new(tile)])),
                    )
                })
                .collect()
        })
        .get(name)
        .cloned()
}

fn parse_icon_regions(mapping: &'static str) -> BTreeMap<&'static str, IconRegion> {
    mapping
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields = line.split('|').collect::<Vec<_>>();
            if fields.len() < 8 {
                return None;
            }

            let name = fields[1].trim();
            let x0 = fields[4].trim().parse::<u32>().ok()?;
            let x1 = fields[5].trim().parse::<u32>().ok()?;
            let y0 = fields[6].trim().parse::<u32>().ok()?;
            let y1 = fields[7].trim().parse::<u32>().ok()?;
            if name.is_empty()
                || x0 >= ICON_ATLAS_WIDTH
                || y0 >= ICON_ATLAS_HEIGHT
                || x1 < x0
                || y1 < y0
                || x1 >= ICON_ATLAS_WIDTH
                || y1 >= ICON_ATLAS_HEIGHT
            {
                return None;
            }

            Some((
                name,
                IconRegion {
                    x: x0,
                    y: y0,
                    width: x1 - x0 + 1,
                    height: y1 - y0 + 1,
                },
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{ICON_ATLAS_HEIGHT, ICON_ATLAS_WIDTH, icon_regions};

    #[test]
    fn every_catalog_command_has_a_named_vector_icon() {
        let icons = icon_regions();
        let manifest: serde_json::Value =
            serde_json::from_str(include_str!("../../../assets/tool-icons/commands.json")).unwrap();
        let designs = manifest["commands"].as_object().unwrap();
        let catalog = crate::MeshcraftApp::command_catalog();
        assert_eq!(catalog.len(), designs.len());
        for command in catalog {
            let id = command.id.as_str();
            assert_eq!(
                command.presentation.icon_key.as_deref(),
                Some(id),
                "{id} must use its own command icon"
            );
            assert!(icons.contains_key(id), "{id} has no atlas tile");
            assert!(
                designs.contains_key(id),
                "{id} has no explicit semantic design"
            );
        }
    }

    #[test]
    fn current_tool_icons_are_mapped_inside_the_atlas() {
        let regions = icon_regions();
        for name in [
            "select",
            "construction_line",
            "rectangle",
            "cylinder",
            "revolve",
            "camera_rotating_operation",
        ] {
            let region = regions
                .get(name)
                .unwrap_or_else(|| panic!("missing icon {name}"));
            assert_eq!((region.width, region.height), (32, 32));
            assert!(region.x + region.width <= ICON_ATLAS_WIDTH);
            assert!(region.y + region.height <= ICON_ATLAS_HEIGHT);
        }
        assert!(regions.len() >= 80);
    }
}
