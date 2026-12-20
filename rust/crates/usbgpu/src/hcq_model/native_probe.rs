//! Structural dispatch only. No kernels run and all USB reads return zero.
use super::*;
struct Mock(u64, usize);
impl Host for Mock {
    fn poll(&mut self) -> Result<(), Error> {
        Ok(())
    }
    fn call(
        &mut self,
        kind: crate::hcq_vm::Function,
        a: &[u64],
        m: &mut Memory,
    ) -> Result<u64, Error> {
        self.1 += 1;
        assert!(self.1 < 10000);
        assert_eq!(a[0], 1);
        match kind {
            crate::hcq_vm::Function::Control => {
                m.read(a[5], a[6] as usize)?;
                Ok(a[6])
            }
            crate::hcq_vm::Function::Bulk => {
                let bytes = m.read_mut(a[2], a[3] as usize)?;
                if a[1] == 129 {
                    bytes.fill(0);
                }
                if a[4] != 0 {
                    m.write(a[4], &(a[3] as u32).to_le_bytes())?;
                }
                Ok(0)
            }
        }
    }
}
impl Device for Mock {
    fn scratch_waves(&self) -> Result<u32, Error> {
        Ok(512)
    }
    fn allocate(&mut self, r: Request<'_>) -> Result<Allocation, Error> {
        self.0 += 1;
        Ok(Allocation {
            key: self.0,
            device: self.0 << 32,
            host: (self.0 + 1000) << 32,
            bytes: r.bytes.max(1),
        })
    }
    fn write(&mut self, b: Allocation, offset: u64, data: &[u8]) -> Result<(), Error> {
        assert!(offset + data.len() as u64 <= b.bytes);
        Ok(())
    }
    fn read(&mut self, _: Allocation, _: &mut [u8]) -> Result<(), Error> {
        unreachable!()
    }
    fn synchronize(&mut self) -> Result<(), Error> {
        Ok(())
    }
}
#[test]
#[ignore = "requires a staged asset tree and original precompiled models"]
fn native_dispatch_without_python() {
    let p = std::path::PathBuf::from(std::env::var_os("SSIKSSIK_NATIVE_PROBE").unwrap());
    let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let library = crate::library::Library::for_runtime(&repo);
    let models = library.available().unwrap();
    assert!(!models.is_empty());
    for (key, entry) in models {
        let manifest: crate::model::Manifest =
            serde_json::from_value(entry["egpu"].clone()).unwrap();
        if crate::spt::find(&manifest.sha256).is_some() {
            continue;
        }
        let path = p
            .join("precompiled")
            .join(&manifest.sha256)
            .join("model.pkl");
        println!("Checking {key} ({})", manifest.sha256);
        assert!(manifest.validate());
        assert_eq!(path.metadata().unwrap().len(), manifest.size);
        assert_eq!(
            crate::model_delivery::precompiled::installed(&manifest, &p, &p.join("assets"))
                .unwrap()
                .as_ref(),
            Some(&path)
        );
        let b = crate::worker_artifact::bind(&path, &p.join("assets")).unwrap();
        assert!(!b.is_python_fallback());
        let a = crate::worker_artifact::prepare(
            &path,
            b.root(),
            [1344, 760],
            Some(b.manifest_sha256()),
        )
        .unwrap();
        let mut model = Model::load(&a.descriptor, &path, Mock(0, 0)).unwrap();
        model.run().unwrap();
        model.run().unwrap();
        assert!(model.device.1 > 0);
        println!("USB calls {}", model.device.1);
        model.reset_recurrent().unwrap();
        assert_eq!(
            model.output_size("outputs").unwrap(),
            a.info.output_count * 4
        );
    }
}
