pub(crate) mod brotli;
pub(crate) mod compression;
mod files;
mod html;
mod index;
mod manifest;
pub(crate) mod mime;
pub(crate) mod request;

use crate::{config::Config, http::Body, http_response::text, static_assets::Assets, Error, Value};
use hyper::{header, Request, Response, StatusCode};
use std::{path::Path, sync::Arc};

pub struct StaticWeb {
    config: Config,
    packaged: bool,
    assets: Assets,
    manifest: manifest::ManifestLoader,
}

pub(crate) async fn file_response<T>(
    path: &Path,
    request: &Request<T>,
) -> Result<Response<Body>, Error> {
    let path = path.to_path_buf();
    let request = request::FileRequest::from_request(request);
    tokio::task::spawn_blocking(move || files::file_response(&path, &request))
        .await
        .map_err(|error| Error::Source(error.to_string()))?
}

pub(crate) async fn file_response_with_headers<T>(
    path: &Path,
    request: &Request<T>,
    preset: hyper::HeaderMap,
) -> Result<Response<Body>, Error> {
    let mut response = file_response(path, request).await?;
    response.headers_mut().extend(preset);
    Ok(response)
}

impl StaticWeb {
    pub fn validate(&self) -> Result<(), Error> {
        self.config.validate()?;
        match std::fs::canonicalize(&self.config.shared_assets) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(Error::Source(
                format!("'{}' does not exist", self.config.shared_assets.display()),
            )),
            Err(error) => Err(error.into()),
            Ok(root) if !root.is_dir() => Err(Error::Source(format!(
                "'{}' is not a directory",
                self.config.shared_assets.display()
            ))),
            Ok(_) => Ok(()),
        }
    }

    pub fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            packaged: config
                .repository
                .join("rust/runtime-manifest.json")
                .is_file(),
            config,
            assets: Assets::default(),
            manifest: manifest::ManifestLoader::default(),
        })
    }

    pub fn start_precompress(self: &Arc<Self>) -> tokio::task::JoinHandle<Result<(), Error>> {
        if self.packaged {
            return tokio::spawn(async { Ok(()) });
        }
        let web = Arc::clone(self);
        tokio::task::spawn_blocking(move || web.assets.precompress(&web.config.web))
    }

    pub async fn handle<T>(
        self: &Arc<Self>,
        request: &Request<T>,
        bootstrap: Option<Value>,
    ) -> Response<Body> {
        self.handle_with_bootstrap(request, move || {
            bootstrap
                .ok_or_else(|| Error::Source("index bootstrap dependency is unavailable".into()))
        })
        .await
    }

    /// Builds bootstrap after the index loads, preserving source recovery ordering.
    /// File responses, method rejection and index recovery skip the callback.
    pub async fn handle_with_bootstrap<T, F>(
        self: &Arc<Self>,
        request: &Request<T>,
        bootstrap: F,
    ) -> Response<Body>
    where
        F: FnOnce() -> Result<Value, Error> + Send + 'static,
    {
        let mut request = request::FileRequest::from_request(request);
        if !request.get && !request.head {
            let mut result = text(
                StatusCode::METHOD_NOT_ALLOWED,
                "405: Method Not Allowed",
                request.head,
            );
            result
                .headers_mut()
                .insert(header::ALLOW, header::HeaderValue::from_static("GET,HEAD"));
            return result;
        }
        let head = request.head;
        let result = if request.path == "/" {
            index::handle(self, bootstrap, head).await
        } else {
            let web = Arc::clone(self);
            match tokio::task::spawn_blocking(move || {
                if ["/js/", "/css/", "/assets/"]
                    .iter()
                    .any(|prefix| request.path.starts_with(prefix))
                {
                    if web.packaged {
                        // A verified runtime is immutable. Serve the packaged bytes
                        // without writing or selecting unverified compression caches.
                        request.headers.remove(header::ACCEPT_ENCODING);
                    } else {
                        web.assets.refresh(&web.config.web, &request.path)?;
                    }
                }
                let mut result = files::handle(&web.config, &request)?;
                if web
                    .assets
                    .immutable(&web.config.web, &request.path, request.query.as_deref())
                    && !result.headers().contains_key(header::CACHE_CONTROL)
                {
                    result.headers_mut().insert(
                        header::CACHE_CONTROL,
                        header::HeaderValue::from_static("public, max-age=31536000, immutable"),
                    );
                }
                Ok(result)
            })
            .await
            {
                Ok(result) => result,
                Err(error) => Err(Error::Source(error.to_string())),
            }
        };
        result.unwrap_or_else(|error| {
            eprintln!("static request: {error}");
            text(
                StatusCode::INTERNAL_SERVER_ERROR,
                "500 Internal Server Error\n\nServer got itself in trouble",
                head,
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use std::fs;

    #[tokio::test]
    async fn stale_json_sidecars_are_refreshed_only_in_source_mode() {
        use flate2::read::{GzDecoder, GzEncoder};
        use std::io::Read;

        let mut stale = Vec::new();
        GzEncoder::new(&br#"{"v":1}"#[..], flate2::Compression::fast())
            .read_to_end(&mut stale)
            .unwrap();
        let current = br#"{"v":2}"#;
        for packaged in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let config = Config::from_environment(root);
            let path = config.web.join("assets/models.json");
            let gzip = path.with_extension("json.gz");
            let brotli = path.with_extension("json.br");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, current).unwrap();
            fs::write(&gzip, &stale).unwrap();
            fs::write(&brotli, "invalid").unwrap();
            if packaged {
                fs::create_dir(root.join("rust")).unwrap();
                fs::write(root.join("rust/runtime-manifest.json"), "{}").unwrap();
            }
            let web = StaticWeb::new(config);
            let request = Request::get("/assets/models.json?v=1")
                .header(header::ACCEPT_ENCODING, "gzip")
                .body(())
                .unwrap();
            let response = web.handle(&request, None).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
            assert!(!response.headers().contains_key(header::CACHE_CONTROL));
            if packaged {
                assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
                assert_eq!(
                    response.into_body().collect().await.unwrap().to_bytes(),
                    &current[..]
                );
                assert_eq!(fs::read(gzip).unwrap(), stale);
                assert_eq!(fs::read(brotli).unwrap(), b"invalid");
            } else {
                assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
                let bytes = response.into_body().collect().await.unwrap().to_bytes();
                let mut decoded = Vec::new();
                GzDecoder::new(&bytes[..])
                    .read_to_end(&mut decoded)
                    .unwrap();
                assert_eq!(decoded, current);
                if let Some(codec) = super::brotli::Brotli::load() {
                    assert!(codec.matches(&fs::read(brotli).unwrap(), current));
                } else {
                    assert!(!brotli.exists());
                }
            }
        }
    }

    #[tokio::test]
    async fn packaged_scripts_are_served_without_writing_or_trusting_sidecars() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = Config::from_environment(root);
        let js = config.web.join("js");
        fs::create_dir_all(&js).unwrap();
        fs::create_dir(root.join("rust")).unwrap();
        fs::write(root.join("rust/runtime-manifest.json"), "{}").unwrap();
        fs::write(js.join("app.js"), "original").unwrap();
        fs::write(js.join("app.js.br"), "stale").unwrap();
        let web = StaticWeb::new(config);
        web.start_precompress().await.unwrap().unwrap();
        let request = Request::get("/js/app.js")
            .header(header::ACCEPT_ENCODING, "gzip, br")
            .body(())
            .unwrap();
        let response = web.handle(&request, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        assert_eq!(
            response.into_body().collect().await.unwrap().to_bytes(),
            "original"
        );
        assert_eq!(fs::read(js.join("app.js.br")).unwrap(), b"stale");
        assert!(!js.join("app.js.gz").exists());
    }
}
