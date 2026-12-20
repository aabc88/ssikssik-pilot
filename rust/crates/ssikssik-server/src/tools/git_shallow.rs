//! Keep a depth-limited device checkout connected to its tracked branches.
//! Remote branch menus only need advertised names, never the other trees.
use super::{
    context::Context,
    runner::{Command, Completed, Failure},
};
use std::{collections::BTreeMap, time::Duration};

const UPSTREAMS: &[&str] = &[
    "for-each-ref",
    "--format=%(upstream:remotename)%09%(upstream:remoteref)",
    "refs/heads",
];

fn tracked<'a>(upstreams: &'a str, remote: &'a str) -> impl Iterator<Item = &'a str> {
    upstreams.lines().filter_map(move |line| {
        let (owner, reference) = line.split_once('\t')?;
        (owner == remote).then_some(reference.strip_prefix("refs/heads/")?)
    })
}

fn heads(output: &str) -> BTreeMap<&str, &str> {
    output
        .lines()
        .filter_map(|line| {
            let (sha, head) = line.split_once("\trefs/heads/")?;
            (matches!(sha.len(), 40 | 64) && sha.bytes().all(|c| c.is_ascii_hexdigit()))
                .then_some((head, sha))
        })
        .collect()
}

fn result(code: i32, output: String) -> Completed {
    Completed {
        code,
        output,
        streams: None,
    }
}

impl Context {
    // Keep diagnostics out of parsed refs even when a streaming job is active.
    async fn query_refs(&self, args: &[&str]) -> Result<Completed, Failure> {
        let argv: Vec<_> = std::iter::once("git")
            .chain(args.iter().copied())
            .map(str::to_owned)
            .collect();
        let mut done = self
            .runner
            .sync(Command {
                argv: &argv,
                cwd: Some(&self.config.paths.repository),
                timeout: Some(Duration::from_secs(30)),
            })
            .await?;
        if done.code == 0 {
            if let Some((stdout, _)) = done.streams.take() {
                done.output = stdout.trim_end().to_owned();
            }
        } else {
            self.append(&done.output)?;
        }
        Ok(done)
    }

    /// Return the advertised list for shallow checkouts. The origin-only
    /// reset menu uses short names; the all-remotes menu needs remote/name.
    pub(super) async fn fetch_refs(
        &self,
        all: bool,
    ) -> Result<(Completed, Option<String>), Failure> {
        let shallow = self
            .query_refs(&["rev-parse", "--is-shallow-repository"])
            .await?;
        if shallow.code != 0 {
            return Ok((shallow, None));
        }
        if shallow.output == "false" {
            let fetch = if all {
                self.git(&["fetch", "--all", "--prune", "--no-tags"], 180, true)
                    .await?
            } else {
                self.git(&["fetch", "origin", "--prune"], 300, true).await?
            };
            return Ok((fetch, None));
        }

        let remotes = if all {
            let names = self.query_refs(&["remote"]).await?;
            if names.code != 0 {
                return Ok((names, None));
            }
            names.output
        } else {
            "origin".into()
        };
        let upstreams = self.query_refs(UPSTREAMS).await?;
        if upstreams.code != 0 {
            return Ok((upstreams, None));
        }
        let mut logs = Vec::new();
        let mut listed = Vec::new();
        let timeout = if all { 180 } else { 300 };
        for remote in remotes.lines() {
            let refs = self
                .query_refs(&["ls-remote", "--heads", "--", remote])
                .await?;
            if refs.code != 0 {
                return Ok((refs, None));
            }
            let advertised = heads(&refs.output);
            for name in advertised.keys() {
                listed.push(if all {
                    format!("{remote}/{name}")
                } else {
                    name.to_string()
                });
            }
            // Include the upstream of every local branch, including renamed branches.
            // Never pass an empty refspec list: it would fetch the configured wildcard.
            let mut specs: Vec<String> = tracked(&upstreams.output, remote)
                .filter(|name| advertised.contains_key(name))
                .map(|name| format!("+refs/heads/{name}:refs/remotes/{remote}/{name}"))
                .collect();
            specs.sort_unstable();
            specs.dedup();
            if !specs.is_empty() {
                let mut args = vec!["fetch", "--prune", "--no-tags", "--", remote];
                args.extend(specs.iter().map(String::as_str));
                let fetched = self.git(&args, timeout, true).await?;
                if fetched.code != 0 {
                    return Ok((fetched, None));
                }
                if !fetched.output.is_empty() {
                    logs.push(fetched.output);
                }
            }
            let pruned = self
                .git(&["remote", "prune", "--", remote], timeout, true)
                .await?;
            if pruned.code != 0 {
                return Ok((pruned, None));
            }
            if !pruned.output.is_empty() {
                logs.push(pruned.output);
            }
        }
        Ok((result(0, logs.join("\n")), Some(listed.join("\n"))))
    }

    /// The native installer stages a remote-tracking ref, so refresh it even
    /// when a local branch with the same name exists. Never stage a deleted tip.
    pub(super) async fn fetch_branch(
        &self,
        remote: &str,
        name: &str,
        explicit_remote: bool,
    ) -> Result<Completed, Failure> {
        let shallow = self
            .query_refs(&["rev-parse", "--is-shallow-repository"])
            .await?;
        if shallow.code != 0 {
            return Ok(shallow);
        }
        if shallow.output == "false" {
            return if explicit_remote {
                self.git(&["fetch", "--prune", "--", remote], 300, true)
                    .await
            } else {
                self.git(&["fetch", "origin", "--prune"], 300, true).await
            };
        }
        let source = format!("refs/heads/{name}");
        let valid = self.query_refs(&["check-ref-format", &source]).await?;
        if valid.code != 0 {
            return Ok(valid);
        }
        let refs = self
            .query_refs(&["ls-remote", "--heads", "--", remote, &source])
            .await?;
        if refs.code != 0 {
            return Ok(refs);
        }
        let Some(&tip) = heads(&refs.output).get(name) else {
            let message = format!("Remote branch {remote}/{name} not found");
            self.append(&message)?;
            return Ok(result(1, message));
        };
        let target = format!("refs/remotes/{remote}/{name}");
        let current = self
            .git(&["rev-parse", "--verify", "--quiet", &target], 15, false)
            .await?;
        if current.code == 0 && current.output.trim() == tip {
            return Ok(result(0, String::new()));
        }

        let upstreams = self.query_refs(UPSTREAMS).await?;
        if upstreams.code != 0 {
            return Ok(upstreams);
        }
        let spec = format!("+{source}:{target}");
        let mut args = vec!["fetch", "--no-tags"];
        // Adding --depth=1 to a known commit cuts its existing ancestry.
        if !tracked(&upstreams.output, remote).any(|branch| branch == name)
            && self.git(&["cat-file", "-e", tip], 15, false).await?.code != 0
        {
            args.push("--depth=1");
        }
        args.extend(["--", remote, &spec]);
        self.git(&args, 300, true).await
    }
}
