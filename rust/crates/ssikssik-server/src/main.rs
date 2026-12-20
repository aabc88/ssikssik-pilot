use openpilot_ssikssik_server::{
    config::{runtime_repository, Config},
    http::{serve, Application},
    params::Backend,
    Error,
};
use std::{env, path::PathBuf};

async fn shutdown() {
    let mut terminate =
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
    tokio::select! { _ = tokio::signal::ctrl_c() => {}, _ = terminate.recv() => {} }
}

fn parse_cores(input: &str) -> Result<Vec<usize>, ()> {
    let mut cores = Vec::new();
    for part in input.split(',').filter(|part| !part.trim().is_empty()) {
        cores.push(part.trim().parse::<usize>().map_err(|_| ())?);
    }
    if cores.is_empty() {
        cores = vec![0, 1, 2];
    }
    Ok(cores)
}

fn affinity() {
    if cfg!(target_os = "linux") && std::path::Path::new("/TICI").is_file() {
        let result = (|| {
            let input = env::var("CARROT_WEB_CORES").unwrap_or_default();
            let cores = parse_cores(&input)?;
            let mut mask = nix::sched::CpuSet::new();
            for core in cores {
                mask.set(core).map_err(|_| ())?;
            }
            nix::sched::sched_setaffinity(nix::unistd::Pid::from_raw(0), &mask).map_err(|_| ())
        })();
        if result.is_err() {
            println!("[carrot_server] failed to set core affinity");
        }
    }
}

async fn run() -> Result<(), Error> {
    affinity();
    let mut host = "0.0.0.0".to_owned();
    let mut port = 7000_u16;
    let mut settings = None;
    let mut arguments = env::args().skip(1);
    while let Some(argument) = arguments.next() {
        let (name, inline) = argument
            .split_once('=')
            .map_or((argument.as_str(), None), |(name, value)| {
                (name, Some(value))
            });
        let mut value = || {
            inline
                .map(str::to_owned)
                .or_else(|| arguments.next())
                .ok_or_else(|| Error::Source(format!("argument {name}: expected one argument")))
        };
        match name {
            "--host" => host = value()?,
            "--port" => {
                port = value()?
                    .parse()
                    .map_err(|_| Error::Source("argument --port: invalid int value".into()))?
            }
            "--settings" => settings = Some(PathBuf::from(value()?)),
            "-h" | "--help" => {
                println!("usage: openpilot-ssikssik-server [-h] [--host HOST] [--port PORT] [--settings SETTINGS]");
                return Ok(());
            }
            _ => return Err(Error::Source(format!("unrecognized arguments: {argument}"))),
        }
    }
    let repository = runtime_repository()?;
    let mut config = Config::from_environment(&repository);
    if let Some(settings) = settings {
        config.settings = settings;
    }
    config.validate()?;
    openpilot_ssikssik_server::static_web::StaticWeb::new(config.clone()).validate()?;
    if !config.settings.exists() {
        println!(
            "[WARN] settings file not found: {}",
            config.settings.display()
        );
    }
    // Do not migrate or initialize persistent state if another service still
    // owns the port during a handover.
    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
    println!(
        "[carrot_server] serving {} on {host}:{port}",
        config.web.display()
    );
    config.migrate_legacy_state();
    let params = openpilot_params::Params::for_runtime()?;
    let backend = Backend::native(params.clone(), config.state.clone());
    let launcher = env::current_exe()?.with_file_name("openpilot-process-child");
    let git_status = openpilot_ssikssik_server::git_status::Service::original(launcher, params);
    serve(
        Application::for_runtime(config, backend, git_status),
        listener,
        shutdown(),
    )
    .await
}

fn main() {
    if let Err(error) = openpilot_managed_entry::runtime(
        "openpilot.selfdrive.ssikssik.ssikssik_server",
        "ssikssik_server",
        || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(openpilot_managed_entry::StepError::raised)?;
            runtime
                .block_on(run())
                .map_err(openpilot_managed_entry::StepError::raised)
        },
    ) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::parse_cores;

    #[test]
    fn default_affinity_uses_background_cores_0_1_2() {
        assert_eq!(parse_cores(""), Ok(vec![0, 1, 2]));
        assert_eq!(parse_cores(" ,  "), Ok(vec![0, 1, 2]));
        assert_eq!(parse_cores("2, 3"), Ok(vec![2, 3]));
        assert_eq!(parse_cores("not-a-core"), Err(()));
    }
}
