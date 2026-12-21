use crate::{
    bridge::ffi,
    config::Config,
    draw::{Draw, TextDraw},
    geometry::{Point, Rect},
    text::{Font, Measure},
    Error,
};
use std::{
    collections::HashMap,
    marker::PhantomData,
    path::{Path, PathBuf},
    rc::Rc,
};
#[derive(Clone, Copy, Debug)]
pub struct TextureOptions {
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub premultiply: bool,
    pub keep_aspect: bool,
    pub flip_x: bool,
}
impl Default for TextureOptions {
    fn default() -> Self {
        Self {
            width: None,
            height: None,
            premultiply: false,
            keep_aspect: true,
            flip_x: false,
        }
    }
}
pub struct Window {
    pub config: Config,
    pub dimensions: (f32, f32),
    pub title: String,
    pub spinner: bool,
    pub build_ui: bool,
    pub language: String,
}
pub struct Renderer {
    texture_releases: Rc<std::cell::RefCell<Vec<u32>>>,
    resource_releases: Rc<std::cell::RefCell<Vec<resources::Release>>>,
    pub(crate) surface: cxx::UniquePtr<ffi::Surface>,
    pub config: Config,
    pub(crate) dimensions: (f32, f32),
    pub(crate) polygon_shader: Option<u32>,
    camera_shaders: [Option<u32>; 6],
    normal: u32,
    medium: u32,
    pretendard: u32,
    display: Option<u32>,
    korean: Option<u32>,
    fallback: bool,
    fonts: HashMap<String, u32>,
    coverage: HashMap<u32, FontCoverage>,
    comma: Option<u32>,
    track: Option<u32>,
    _thread: PhantomData<Rc<()>>,
}
impl Renderer {
    pub fn new(
        config: Config,
        assets: &Path,
        spinner: bool,
        language: &str,
    ) -> Result<Self, Error> {
        Self::new_window(
            Window {
                config,
                dimensions: (config.width(), config.height()),
                title: if spinner {
                    "Spinner".into()
                } else {
                    "Text Viewer".into()
                },
                spinner,
                build_ui: false,
                language: language.into(),
            },
            assets,
        )
    }
    pub fn new_window(window: Window, assets: &Path) -> Result<Self, Error> {
        let Window {
            config,
            dimensions,
            title,
            spinner,
            build_ui,
            language,
        } = window;
        if !dimensions.0.is_finite()
            || !dimensions.1.is_finite()
            || dimensions.0 <= 0.0
            || dimensions.1 <= 0.0
        {
            return Err(Error::Contract(
                "window dimensions must be finite and positive",
            ));
        }
        let scaled = |value: f32| {
            let value = crate::number::integer(value * config.scale)?;
            Ok::<_, Error>(value + value % 2)
        };
        let mut surface = ffi::create(
            scaled(dimensions.0)?,
            scaled(dimensions.1)?,
            &title,
            32 | if std::env::var("ENABLE_VSYNC").as_deref() == Ok("1") {
                64
            } else {
                0
            },
        )?;
        let default_fps = config.default_fps();
        surface.pin_mut().target_fps(
            if std::env::var("OFFSCREEN").as_deref() == Ok("1") || config.display_paced(default_fps)
            {
                0
            } else {
                default_fps
            },
        );
        if config.scale != 1.0 {
            surface
                .pin_mut()
                .render_target(scaled(dimensions.0)?, scaled(dimensions.1)?)?;
        }
        let font_root = assets.join("fonts");
        let mut fonts = HashMap::new();
        let mut coverage = HashMap::new();
        // Boot timing: glyph atlas generation for large fonts is CPU work on C3/C4.
        let fonts_started = std::time::Instant::now();
        let mut font_times = Vec::new();
        for &name in font_names(config.big, spinner) {
            if fonts.contains_key(name) {
                continue;
            }
            let font_started = std::time::Instant::now();
            let source = resolve_font(&font_root, name);
            let spec = font_spec(name);
            let atlas = source.extension().is_some_and(|ext| ext == "fnt");
            let fill = if !atlas {
                spec.fill
                    .map(|file| font_root.join(file))
                    .filter(|path| path.exists())
            } else {
                None
            };
            let fill_str = match &fill {
                Some(path) => path
                    .to_str()
                    .ok_or(Error::Contract("font fill path is not UTF-8"))?,
                None => "",
            };
            let points = font_points(name);
            let id = surface.pin_mut().font_with_fill(
                source
                    .to_str()
                    .ok_or(Error::Contract("font path is not UTF-8"))?,
                fill_str,
                spec.size,
                spec.padding,
                &points,
                atlas,
                name != "unifont",
            )?;
            let codepoints = surface.font_codepoints(id)?;
            coverage.insert(id, FontCoverage::from_codepoints(codepoints));
            fonts.insert(name, id);
            font_times.push(format!("{name}={}", font_started.elapsed().as_millis()));
        }
        eprintln!(
            "startup-ui fonts: spinner={spinner} total_ms={} {}",
            fonts_started.elapsed().as_millis(),
            font_times.join(" ")
        );
        let normal = *fonts
            .get(if config.big {
                "Inter-Regular"
            } else {
                "WantedSans-SemiBold"
            })
            .ok_or(Error::Contract("normal font missing"))?;
        let medium = *fonts
            .get(if config.big {
                "Inter-Medium"
            } else {
                "WantedSans-SemiBold"
            })
            .unwrap_or(&normal);
        let pretendard = *fonts
            .get(if config.big {
                "Pretendard-SemiBold"
            } else {
                "WantedSans-SemiBold"
            })
            .ok_or(Error::Contract("Pretendard font missing"))?;
        let display = if config.big {
            fonts.get("KaiGenGothicKR-Bold").copied()
        } else {
            Some(normal)
        };
        let korean = if config.big {
            display
        } else {
            fonts.get("WantedSans-KR-SemiBold").copied()
        };
        let mut renderer = Self {
            texture_releases: Rc::default(),
            resource_releases: Rc::default(),
            camera_shaders: [None; 6],
            surface,
            config,
            dimensions,
            polygon_shader: None,
            normal,
            medium,
            pretendard,
            display,
            korean,
            fallback: matches!(language.as_str(), "th" | "zh-CHT" | "zh-CHS" | "ko" | "ja"),
            fonts: fonts
                .into_iter()
                .map(|(name, id)| (name.to_owned(), id))
                .collect(),
            coverage,
            comma: None,
            track: None,
            _thread: PhantomData,
        };
        if spinner {
            let size = crate::number::integer(config.spinner().texture)?;
            let prefix = if build_ui {
                "images/spinner_"
            } else {
                "img_spinner_"
            };
            renderer.comma = Some(renderer.load_texture(
                &assets.join(format!("{prefix}comma.png")),
                size,
                false,
            )?);
            renderer.track = Some(renderer.load_texture(
                &assets.join(format!("{prefix}track.png")),
                size,
                true,
            )?);
        }
        Ok(renderer)
    }
}
mod assets;
mod fonts;
mod frame;
mod paint;
use fonts::{font_names, font_points, font_spec, resolve_font, FontCoverage};
use paint::convert;

mod camera;
mod dynamic;
pub use dynamic::{DecodedImage, DynamicTexture};
mod cluster;
pub use cluster::{RawImage, RawTextDraw, RawTextPaint, TextureFilter};
mod overlay;
mod resources;
mod three_d;
mod two_d;
use resources::vector;
pub use resources::{
    MeshResource, ModelPaint, ModelResource, RenderTarget, ShaderResource, TargetInfo, TargetPaint,
    Vector3,
};
pub use three_d::{Camera3D, PointBuffer3D};
pub use two_d::{PointBuffer2D, RawPoint};
