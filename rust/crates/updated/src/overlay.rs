use crate::{common, process::args, report, updater::Updater, Error};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};
fn text(path: &Path) -> Result<&str, Error> {
    path.to_str()
        .ok_or(Error::Contract("non UTF8 updater path"))
}
fn remove_staging_dir(
    directory: &Path,
    commands: &mut dyn crate::process::Commands,
    remove_tree: impl Fn(&Path) -> Result<(), Error>,
) -> Result<(), Error> {
    if !directory.try_exists()? {
        return Ok(());
    }
    match remove_tree(directory) {
        Ok(()) => Ok(()),
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            commands.run(&args(&["sudo", "rm", "-rf", text(directory)?]), None)?;
            if directory.try_exists()? {
                remove_tree(directory)?;
            }
            Ok(())
        }
        Err(error) => Err(error),
    }
}
fn agnos_manifest_for_device(device_type: &str) -> Result<&'static str, Error> {
    let normalized = device_type.trim().to_ascii_lowercase();
    let board = normalized.strip_prefix("comma ").unwrap_or(&normalized);
    match board {
        "mici" | "c4" => Ok("agnos.json"),
        "tizi" | "c3x" => Ok("agnos-carrot.json"),
        "tici" | "c3" => Ok("agnos-tici.json"),
        _ => Err(Error::Contract("unknown AGNOS device model")),
    }
}
impl Updater<'_> {
    pub fn dismount_overlay(&mut self) -> Result<(), Error> {
        let merged = self.context.paths.merged();
        if common::is_mount(&merged) {
            report::info(self.context.logger, "unmounting existing overlay")?;
            self.context
                .commands
                .run(&args(&["sudo", "umount", "-l", text(&merged)?]), None)?;
        }
        Ok(())
    }
    pub fn init_overlay(&mut self) -> Result<(), Error> {
        let paths = self.context.paths.clone();
        let merged = paths.merged();
        fs::create_dir_all(&paths.staging)?;
        let transaction_lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(paths.staging.join(".runtime-update.lock"))?;
        transaction_lock
            .try_lock()
            .map_err(|_| Error::Contract("native source/package transaction is busy"))?;
        if paths
            .staging
            .join(".runtime-update-journal.json")
            .try_exists()?
        {
            return Err(Error::Contract(
                "pending activation journal requires startup recovery",
            ));
        }
        if paths.overlay_init().is_file() && common::is_mount(&merged) {
            let new_files = self.context.commands.run(
                &args(&[
                    "find",
                    text(&paths.base.join(".git"))?,
                    "-newer",
                    text(&paths.overlay_init())?,
                ]),
                None,
            )?;
            if new_files.lines().next().is_none() {
                return Ok(());
            }
            report::info(
                self.context.logger,
                ".git directory changed, recreating overlay",
            )?;
        }
        report::info(self.context.logger, "preparing new safe staging area")?;
        let ready = common::read_standalone_ready(&paths.finalized()).is_some();
        if !ready {
            self.params.put_bool("UpdateAvailable", false)?;
            common::set_consistent_flag(&paths, &paths.finalized(), false)?;
        }
        self.dismount_overlay()?;
        // Keep complete rollback checkouts, package helpers and the transaction
        // lock. Only the updater's disposable overlay directories are recreated.
        for directory in [
            &paths.upper(),
            &paths.metadata(),
            &merged,
            &paths.finalized(),
        ] {
            if directory == &paths.finalized() && ready {
                continue;
            }
            remove_staging_dir(directory, self.context.commands, common::remove_tree)?;
        }
        for directory in [&paths.upper(), &paths.metadata(), &merged] {
            fs::DirBuilder::new().mode(0o755).create(directory)?;
        }
        if fs::symlink_metadata(&paths.base)?.dev() != fs::symlink_metadata(&merged)?.dev() {
            return Err(Error::Contract("base and overlay merge directories are on different filesystems; not valid for overlay FS!"));
        }
        let flag = paths.base.join(".overlay_consistent");
        if flag.is_file() {
            fs::remove_file(flag)?;
        }
        common::touch(&paths.overlay_init())?;
        paths.sync()?;
        let options = format!(
            "lowerdir={},upperdir={},workdir={}",
            paths.base.display(),
            paths.upper().display(),
            paths.metadata().display()
        );
        self.context.commands.run(
            &args(&[
                "sudo",
                "mount",
                "-t",
                "overlay",
                "-o",
                &options,
                "none",
                text(&merged)?,
            ]),
            None,
        )?;
        self.context.commands.run(
            &args(&[
                "sudo",
                "chmod",
                "755",
                text(&paths.metadata().join("work"))?,
            ]),
            None,
        )?;
        let diff = self
            .context
            .commands
            .run(&args(&["git", "diff", "--submodule=diff"]), Some(&merged))?;
        self.params.put("GitDiff", diff.as_bytes())?;
        report::info(self.context.logger, &format!("git diff output:\n{diff}"))?;
        Ok(())
    }
    /// The finalized copy is a whole checkout (several GB). On a small disk it
    /// pushed free space under the deleter's floor, and the deleter then
    /// removed every drive log as soon as it closed (C3X Lite, 2026-11-17).
    /// Refuse the copy unless the deleter floor plus a log reserve stays free;
    /// an old copy that cannot be replaced is dropped too, since a start would
    /// install it over a checkout that has moved on.
    fn ensure_copy_space(&mut self) -> Result<(), Error> {
        let paths = self.context.paths;
        let finalized = paths.finalized();
        let reclaim = if finalized.try_exists()? {
            common::tree_bytes(&finalized)?
        } else {
            0
        };
        let needed = common::tree_bytes(&paths.merged())?;
        let (available, total) = common::filesystem_bytes(&paths.staging)?;
        let Some(error) = common::copy_space_shortage(available, reclaim, needed, total) else {
            return Ok(());
        };
        common::set_consistent_flag(paths, &finalized, false)?;
        if finalized.try_exists()? {
            common::remove_tree(&finalized)?;
        }
        Err(error)
    }
    pub fn finalize_update(&mut self) -> Result<(), Error> {
        report::info(
            self.context.logger,
            "creating finalized version of the overlay",
        )?;
        if self
            .context
            .paths
            .base
            .join("rust/runtime-manifest.json")
            .is_file()
        {
            let merged = self.context.paths.merged();
            let target = self.context.commands.run(
                &args(&["git", "rev-parse", "--verify", "HEAD^{commit}"]),
                Some(&merged),
            )?;
            let branch = self.target_branch()?;
            let paths = self.context.paths;
            self.context.commands.run(
                &args(&[
                    text(&paths.base.join("rust/bin/openpilot-runtime-install"))?,
                    "--stage-update",
                    "--root",
                    text(&paths.base)?,
                    "--source",
                    text(&merged)?,
                    "--target",
                    target.trim(),
                    "--branch",
                    &branch,
                    "--staging",
                    text(&paths.staging)?,
                    "--params-root",
                    text(&paths.system("/data/params"))?,
                ]),
                Some(&paths.base),
            )?;
            report::info(
                self.context.logger,
                "verified native source/package update staged for reboot",
            )?;
            return Ok(());
        }
        let paths = self.context.paths;
        self.ensure_copy_space()?;
        common::set_consistent_flag(paths, &paths.finalized(), false)?;
        if paths.finalized().exists() {
            common::remove_tree(&paths.finalized())?;
        }
        common::copy_tree(&paths.merged(), &paths.finalized())?;
        self.context
            .commands
            .run(&args(&["git", "reset", "--hard"]), Some(&paths.finalized()))?;
        self.context.commands.run(
            &args(&[
                "git",
                "submodule",
                "foreach",
                "--recursive",
                "git",
                "reset",
                "--hard",
            ]),
            Some(&paths.finalized()),
        )?;
        report::info(
            self.context.logger,
            "Starting LFS cleanup in finalized update (Git repack skipped)",
        )?;
        let started = self.context.clock.monotonic()?;
        match self
            .context
            .commands
            .run(&args(&["git", "lfs", "prune"]), Some(&paths.finalized()))
        {
            Ok(_) => report::event(
                self.context.logger,
                "Done LFS cleanup",
                serde_json::json!({"duration":(self.context.clock.monotonic()? - started) as f64 / 1e9}),
            )?,
            Err(error @ Error::Command { .. }) => report::exception(
                self.context.logger,
                &format!(
                    "Failed LFS cleanup, took {:.3} s",
                    (self.context.clock.monotonic()? - started) as f64 / 1e9
                ),
                &error,
            )?,
            Err(error) => return Err(error),
        }
        common::finalize_runtime_package(paths, self.context.commands)?;
        report::info(self.context.logger, "done finalizing overlay")?;
        Ok(())
    }
    fn resolve_agnos_manifest(&mut self) -> Result<PathBuf, Error> {
        let merged = self.context.paths.merged();
        let manifest = self
            .context
            .commands
            .run(
                &args(&[
                    "bash",
                    "-c",
                    r#"unset AGNOS_MANIFEST && source launch_env.sh && printf "%s" "${AGNOS_MANIFEST:-}""#,
                ]),
                Some(&merged),
            )?
            .trim()
            .to_owned();
        let device = self.context.hardware.get_device_type()?;
        let expected = agnos_manifest_for_device(&device)?;
        // Older launch scripts omit AGNOS_MANIFEST. Never trust a different board's image.
        if !manifest.is_empty() && manifest != expected {
            return Err(Error::Contract("unknown AGNOS manifest"));
        }
        Ok(merged.join("openpilot/system/hardware/tici").join(expected))
    }
    pub fn handle_agnos_update(&mut self) -> Result<(), Error> {
        let merged = self.context.paths.merged();
        let current = self.context.hardware.get_os_version()?;
        let updated = self
            .context
            .commands
            .run(
                &args(&[
                    "bash",
                    "-c",
                    "unset AGNOS_VERSION && source launch_env.sh && \\\n                          echo -n $AGNOS_VERSION",
                ]),
                Some(&merged),
            )?
            .trim()
            .to_owned();
        report::info(
            self.context.logger,
            &format!(
                "AGNOS version check: {} vs {updated}",
                current.as_deref().unwrap_or("None")
            ),
        )?;
        if current.as_deref() == Some(&updated) {
            return Ok(());
        }
        common::set_consistent_flag(self.context.paths, &self.context.paths.finalized(), false)?;
        report::info(
            self.context.logger,
            &format!("Beginning background installation for AGNOS {updated}"),
        )?;
        self.params.alert("Offroad_NeosUpdate", true, None)?;
        let result = (|| -> Result<(), Error> {
            let manifest = self.resolve_agnos_manifest()?;
            self.context.agnos.update_agnos(&manifest)
        })();
        let clear = self.params.alert("Offroad_NeosUpdate", false, None);
        result?;
        clear
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        common::test_support::{test_env, FakeAgnos, FakeClock, FakeCommands, FakeHardware},
        updater::Context,
        Params,
    };

    #[test]
    fn agnos_manifest_fallback_selects_board_manifest_for_mici_tici_c3_and_tizi() {
        for (device, expected_file) in [
            ("mici", "agnos.json"),
            ("comma mici", "agnos.json"),
            ("tici", "agnos-tici.json"),
            ("c3", "agnos-tici.json"),
            ("tizi", "agnos-carrot.json"),
            ("C3X", "agnos-carrot.json"),
            ("comma C4", "agnos.json"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let (paths, params, mut logger) = test_env(temp.path());
            fs::create_dir_all(paths.merged()).unwrap();
            let hardware = FakeHardware::new(device, Some("19.0"));
            let clock = FakeClock::default();
            let mut agnos = FakeAgnos::default();
            let mut commands = FakeCommands::new(|argv, _| {
                if argv.iter().any(|arg| arg.contains("AGNOS_VERSION")) {
                    Ok("20.8".into())
                } else if argv.iter().any(|arg| arg.contains("AGNOS_MANIFEST")) {
                    Ok(String::new())
                } else {
                    panic!("unexpected command: {argv:?}")
                }
            });
            let mut updater = Updater::new(
                params,
                Context {
                    paths: &paths,
                    commands: &mut commands,
                    hardware: &hardware,
                    agnos: &mut agnos,
                    clock: &clock,
                    logger: &mut logger,
                    is_agnos: true,
                },
            );
            updater.handle_agnos_update().unwrap();
            assert!(updater.params.get("Offroad_NeosUpdate").unwrap().is_none());
            drop(updater);
            let expected = paths
                .merged()
                .join("openpilot/system/hardware/tici")
                .join(expected_file);
            assert_eq!(agnos.calls, vec![(expected, 1)], "device={device}");
        }
    }

    #[test]
    fn agnos_manifest_from_launch_env_is_used_and_validated() {
        // Explicit AGNOS_MANIFEST must agree with the detected board.
        let temp = tempfile::tempdir().unwrap();
        let (paths, params, mut logger) = test_env(temp.path());
        fs::create_dir_all(paths.merged()).unwrap();
        let hardware = FakeHardware::new("tizi", Some("19.0"));
        let clock = FakeClock::default();
        let mut agnos = FakeAgnos::default();
        let mut commands = FakeCommands::new(|argv, _| {
            if argv.iter().any(|arg| arg.contains("AGNOS_VERSION")) {
                Ok("20.8-carrot-bt1".into())
            } else if argv.iter().any(|arg| arg.contains("AGNOS_MANIFEST")) {
                Ok("agnos-carrot.json\n".into())
            } else {
                panic!("unexpected command: {argv:?}")
            }
        });
        let mut updater = Updater::new(
            params,
            Context {
                paths: &paths,
                commands: &mut commands,
                hardware: &hardware,
                agnos: &mut agnos,
                clock: &clock,
                logger: &mut logger,
                is_agnos: true,
            },
        );
        updater.handle_agnos_update().unwrap();
        drop(updater);
        assert_eq!(
            agnos.calls,
            vec![(
                paths
                    .merged()
                    .join("openpilot/system/hardware/tici/agnos-carrot.json"),
                1
            )]
        );
    }

    #[test]
    fn invalid_agnos_targets_are_rejected_before_slot_selection() {
        for (device, manifest, expected_error) in [
            ("tizi", "../evil.json", "unknown AGNOS manifest"),
            ("C3X", "agnos.json", "unknown AGNOS manifest"),
            ("mici", "agnos-carrot.json", "unknown AGNOS manifest"),
            ("tici", "agnos.json", "unknown AGNOS manifest"),
            ("pc", "", "unknown AGNOS device model"),
            ("", "agnos.json", "unknown AGNOS device model"),
            ("other", "agnos-carrot.json", "unknown AGNOS device model"),
        ] {
            let clock = FakeClock::default();
            let temp = tempfile::tempdir().unwrap();
            let (paths, params, mut logger) = test_env(temp.path());
            fs::create_dir_all(paths.merged()).unwrap();
            let hardware = FakeHardware::new(device, Some("19.0"));
            let mut agnos = FakeAgnos {
                on_slot: Some(Box::new(|| panic!("must not select a flash slot"))),
                ..FakeAgnos::default()
            };
            let mut commands = FakeCommands::new(move |argv, _| {
                if argv.iter().any(|arg| arg.contains("AGNOS_VERSION")) {
                    Ok("20.8".into())
                } else if argv.iter().any(|arg| arg.contains("AGNOS_MANIFEST")) {
                    Ok(manifest.into())
                } else {
                    panic!("unexpected command: {argv:?}")
                }
            });
            let mut updater = Updater::new(
                params,
                Context {
                    paths: &paths,
                    commands: &mut commands,
                    hardware: &hardware,
                    agnos: &mut agnos,
                    clock: &clock,
                    logger: &mut logger,
                    is_agnos: true,
                },
            );
            let error = updater.handle_agnos_update().unwrap_err();
            assert!(matches!(error, Error::Contract(message) if message == expected_error));
            assert!(updater.params.get("Offroad_NeosUpdate").unwrap().is_none());
            drop(updater);
            assert!(agnos.calls.is_empty());
        }
    }

    #[test]
    fn handle_agnos_update_clears_offroad_alert_on_flash_error_and_interrupt() {
        for mode in ["flash-error", "interrupted", "slot-error"] {
            let temp = tempfile::tempdir().unwrap();
            let (paths, params, mut logger) = test_env(temp.path());
            fs::create_dir_all(paths.merged()).unwrap();
            let hardware = FakeHardware::new("mici", Some("20.0"));
            let clock = FakeClock::default();
            let root_for_check = temp.path().to_path_buf();
            let mut agnos = if mode == "slot-error" {
                FakeAgnos {
                    on_slot: Some(Box::new(move || {
                        let active = Params::open(&root_for_check)
                            .unwrap()
                            .get("Offroad_NeosUpdate")
                            .unwrap();
                        assert!(active.is_some());
                        Err(Error::Agnos(openpilot_agnos::Error::Contract(
                            "abctl --boot_slot failed".into(),
                        )))
                    })),
                    ..Default::default()
                }
            } else {
                FakeAgnos {
                    on_flash: Some(Box::new(move |_, _| {
                        // Alert must be visible while flashing is in progress.
                        let active = Params::open(&root_for_check)
                            .unwrap()
                            .get("Offroad_NeosUpdate")
                            .unwrap();
                        assert!(active.is_some());
                        if mode == "interrupted" {
                            Err(Error::Interrupted)
                        } else {
                            Err(Error::Agnos(openpilot_agnos::Error::Contract(
                                "simulated flash failure".into(),
                            )))
                        }
                    })),
                    ..Default::default()
                }
            };
            let mut commands = FakeCommands::new(|argv, _| {
                if argv.iter().any(|arg| arg.contains("AGNOS_VERSION")) {
                    Ok("20.8".into())
                } else {
                    Ok("agnos.json".into())
                }
            });
            let mut updater = Updater::new(
                params,
                Context {
                    paths: &paths,
                    commands: &mut commands,
                    hardware: &hardware,
                    agnos: &mut agnos,
                    clock: &clock,
                    logger: &mut logger,
                    is_agnos: true,
                },
            );
            let error = updater.handle_agnos_update().unwrap_err();
            if mode == "interrupted" {
                assert!(matches!(error, Error::Interrupted));
            } else {
                assert!(matches!(error, Error::Agnos(_)));
            }
            assert!(
                updater.params.get("Offroad_NeosUpdate").unwrap().is_none(),
                "Offroad_NeosUpdate leaked after error (mode={mode})"
            );
        }
    }

    #[test]
    fn finalize_update_passes_target_branch_for_standalone_stage_update() {
        for (device, target_param, expected_branch) in [
            ("mici", "ssikssik-rust-next", "ssikssik-rust-next"),
            ("tizi", "release3", "release-tizi"),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let (paths, params, mut logger) = test_env(temp.path());
            fs::create_dir_all(paths.base.join("rust")).unwrap();
            fs::write(paths.base.join("rust/runtime-manifest.json"), b"{}").unwrap();
            fs::create_dir_all(paths.merged()).unwrap();
            params
                .put("UpdaterTargetBranch", target_param.as_bytes())
                .unwrap();
            let hardware = FakeHardware::new(device, Some("20.8"));
            let clock = FakeClock::default();
            let mut agnos = FakeAgnos::default();
            let target_sha = "a".repeat(40);
            let target_sha_clone = target_sha.clone();
            let mut commands = FakeCommands::new(move |argv, _| {
                if argv.first().map(String::as_str) == Some("git")
                    && argv.get(1).map(String::as_str) == Some("rev-parse")
                {
                    Ok(format!("{target_sha_clone}\n"))
                } else {
                    Ok(String::new())
                }
            });
            let mut updater = Updater::new(
                params,
                Context {
                    paths: &paths,
                    commands: &mut commands,
                    hardware: &hardware,
                    agnos: &mut agnos,
                    clock: &clock,
                    logger: &mut logger,
                    is_agnos: false,
                },
            );
            updater.finalize_update().unwrap();
            drop(updater);
            let (stage_argv, stage_cwd) = commands
                .calls
                .iter()
                .find(|(argv, _)| argv.iter().any(|arg| arg == "--stage-update"))
                .expect("expected --stage-update invocation");
            assert_eq!(stage_cwd.as_deref(), Some(paths.base.as_path()));
            let branch_pos = stage_argv
                .iter()
                .position(|arg| arg == "--branch")
                .expect("--branch must be passed to openpilot-runtime-install");
            assert_eq!(
                stage_argv.get(branch_pos + 1).map(String::as_str),
                Some(expected_branch)
            );
            let target_pos = stage_argv
                .iter()
                .position(|arg| arg == "--target")
                .expect("--target must be passed");
            assert_eq!(
                stage_argv.get(target_pos + 1).map(String::as_str),
                Some(target_sha.as_str())
            );
        }
    }

    #[test]
    fn remove_staging_dir_falls_back_to_sudo_rm_rf_on_permission_denied() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();

        // Writable temp directory is removed directly without invoking sudo.
        let writable = temp.path().join("writable");
        fs::create_dir_all(writable.join("nested")).unwrap();
        fs::write(writable.join("nested/file"), b"ok").unwrap();
        let mut commands = FakeCommands::new(|argv, _| panic!("unexpected command: {argv:?}"));
        remove_staging_dir(&writable, &mut commands, common::remove_tree).unwrap();
        assert!(!writable.exists());
        assert!(commands.calls.is_empty());

        // PermissionDenied falls back to `sudo rm -rf <directory>`.
        let protected = temp.path().join("metadata");
        fs::create_dir_all(protected.join("work")).unwrap();
        let mut commands = FakeCommands::new(|argv, cwd| {
            assert_eq!(cwd, None);
            assert_eq!(argv.len(), 4);
            assert_eq!(&argv[..3], &["sudo", "rm", "-rf"][..]);
            fs::remove_dir_all(&argv[3]).unwrap();
            Ok(String::new())
        });
        remove_staging_dir(&protected, &mut commands, |_| {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "EACCES").into())
        })
        .unwrap();
        assert!(!protected.exists());
        assert_eq!(
            commands.calls,
            vec![(
                args(&["sudo", "rm", "-rf", protected.to_str().unwrap()]),
                None
            )]
        );

        // Symlinked directory is rejected without invoking sudo.
        let target = temp.path().join("real-target");
        fs::create_dir_all(&target).unwrap();
        let link = temp.path().join("link-dir");
        symlink(&target, &link).unwrap();
        let mut commands = FakeCommands::new(|argv, _| panic!("unexpected command: {argv:?}"));
        let error = remove_staging_dir(&link, &mut commands, common::remove_tree).unwrap_err();
        assert!(matches!(error, Error::Contract("cannot rmtree a symlink")));
        assert!(commands.calls.is_empty());

        // Non-zero exit from sudo rm -rf propagates as an error.
        let stuck = temp.path().join("stuck");
        fs::create_dir_all(&stuck).unwrap();
        let mut commands = FakeCommands::new(|argv, _| {
            Err(Error::Command {
                command: argv.to_vec(),
                code: 1,
                output: "sudo failed".into(),
            })
        });
        let error = remove_staging_dir(&stuck, &mut commands, |_| {
            Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "EACCES").into())
        })
        .unwrap_err();
        assert!(matches!(error, Error::Command { code: 1, .. }));
    }

    #[test]
    fn init_overlay_falls_back_to_sudo_rm_rf_for_unremovable_metadata_work() {
        use std::os::unix::fs::PermissionsExt;

        struct RestorePermissions(PathBuf);
        impl Drop for RestorePermissions {
            fn drop(&mut self) {
                if self.0.exists() {
                    let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
                }
            }
        }

        let temp = tempfile::tempdir().unwrap();
        let (paths, params, mut logger) = test_env(temp.path());
        fs::create_dir_all(paths.upper()).unwrap();
        let work = paths.metadata().join("work");
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("locked"), b"root-owned").unwrap();
        let _restore = RestorePermissions(work.clone());
        let non_root = !rustix::process::geteuid().is_root();
        if non_root {
            fs::set_permissions(&work, fs::Permissions::from_mode(0o500)).unwrap();
        }

        let metadata_path = paths.metadata();
        let mut commands = FakeCommands::new(|argv, _| {
            if argv.len() == 4 && &argv[..3] == ["sudo", "rm", "-rf"].as_slice() {
                let target = Path::new(&argv[3]);
                let work_dir = target.join("work");
                if work_dir.exists() {
                    fs::set_permissions(&work_dir, fs::Permissions::from_mode(0o700)).unwrap();
                }
                fs::remove_dir_all(target).unwrap();
                Ok(String::new())
            } else {
                Ok(String::new())
            }
        });
        let hardware = FakeHardware::new("mici", Some("20.8"));
        let clock = FakeClock::default();
        let mut agnos = FakeAgnos::default();
        let mut updater = Updater::new(
            params,
            Context {
                paths: &paths,
                commands: &mut commands,
                hardware: &hardware,
                agnos: &mut agnos,
                clock: &clock,
                logger: &mut logger,
                is_agnos: false,
            },
        );
        updater.init_overlay().unwrap();
        drop(updater);
        assert!(paths.upper().is_dir());
        assert!(paths.metadata().is_dir());
        assert!(paths.merged().is_dir());
        if non_root {
            assert!(commands.calls.iter().any(|(argv, cwd)| {
                cwd.is_none()
                    && argv == &args(&["sudo", "rm", "-rf", metadata_path.to_str().unwrap()])
            }));
            assert!(!commands.calls.iter().any(|(argv, _)| {
                argv.len() == 4
                    && &argv[..3] == ["sudo", "rm", "-rf"].as_slice()
                    && argv[3] == paths.upper().to_str().unwrap()
            }));
        }
    }
}
