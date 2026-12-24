//! Only a local process can edit executable definitions. The daemon can
//! rescan this file, but never accepts commands or credentials over HTTP.
use ace_agents::launchers::{Launcher, parse_launchers, swarm};
use anyhow::{Context, Result, ensure};
use clap::Subcommand;
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::PathBuf,
};
use uuid::Uuid;

#[derive(Subcommand)]
pub enum Provider {
    /// List registered commands by ID and label without secrets or arguments
    List,
    /// Ask the daemon to reload the host file and check installed CLIs
    Reload,
    /// Check one JSON definition, supplied by --file or stdin, without saving it
    Validate {
        id: String,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Register a provider locally from --file or stdin, then reload the daemon
    Add {
        id: String,
        #[arg(long)]
        file: Option<PathBuf>,
        /// Explicitly replace an existing definition
        #[arg(long)]
        replace: bool,
    },
    /// Unregister only this ID. Saved messages and provider files remain
    Remove { id: String },
}

fn summary(id: &str, l: &Launcher) -> Value {
    json!({
        "id":id,"selector":format!("@{id}"),"provider":l.provider,"label":l.label,
        "installed":ace_agents::providers::which_binary(&l.command[0]).is_some(),
        "swarm_support":swarm(&l.provider,Some(l)),
    })
}
fn read_definition(id: &str, file: Option<PathBuf>) -> Result<(Value, Value)> {
    let reader: Box<dyn Read> = match file {
        Some(path) => Box::new(fs::File::open(path)?),
        None => Box::new(std::io::stdin()),
    };
    let mut bytes = vec![];
    reader.take(65537).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 65536, "Provider definition exceeds 64 KiB");
    let value: Value =
        serde_json::from_slice(&bytes).context("Supply a single provider object as JSON")?;
    let launcher: Launcher =
        serde_json::from_value(value.clone()).context("Invalid provider definition")?;
    launcher.validate(id)?;
    ensure!(
        std::path::Path::new(&launcher.command[0]).is_absolute()
            || !launcher.command[0].contains('/'),
        "Use an absolute executable path or an executable on PATH"
    );
    Ok((value, summary(id, &launcher)))
}

impl Provider {
    pub fn local(self) -> Result<(Value, bool)> {
        let home = ace_core::ace_home();
        let path = home.join("providers.json");
        let (id, value, replace, result) = match self {
            Self::List => {
                let launchers = ace_agents::chat::launchers()?;
                let items: Vec<_> = launchers.iter().map(|(key, l)| summary(key, l)).collect();
                return Ok((json!(items), false));
            }
            Self::Reload => return Ok((json!({}), true)),
            Self::Validate { id, file } => return Ok((read_definition(&id, file)?.1, false)),
            Self::Add { id, file, replace } => {
                let (value, result) = read_definition(&id, file)?;
                (id, Some(value), replace, result)
            }
            Self::Remove { id } => {
                let result = json!({"removed":id});
                (id, None, false, result)
            }
        };

        ace_core::ensure_data_dir(&home)?;
        let mut open = OpenOptions::new();
        open.write(true).create(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let lock = open.open(home.join(".providers.lock"))?;
        lock.lock()?;
        ensure!(
            !path.is_symlink(),
            "Edit the linked providers.json directly, then run ace provider reload"
        );
        let mut data = if path.try_exists()? {
            let bytes = fs::read(&path)?;
            parse_launchers(&bytes)?;
            serde_json::from_slice::<Value>(&bytes)?
        } else {
            json!({})
        };
        let providers = data.as_object_mut().context("Invalid providers.json")?;
        if let Some(def) = value {
            ensure!(
                replace || !providers.contains_key(&id),
                "Provider ID already exists. Use a new ID or --replace"
            );
            providers.insert(id, def);
        } else {
            ensure!(providers.remove(&id).is_some(), "Unknown provider ID");
        }
        let mut bytes = serde_json::to_vec_pretty(&data)?;
        bytes.push(b'\n');
        parse_launchers(&bytes)?;
        let tmp = home.join(format!(".providers-{}.tmp", Uuid::new_v4()));
        let mut f = open.create_new(true).open(&tmp)?;
        if let Err(e) = f
            .write_all(&bytes)
            .and_then(|_| f.sync_all())
            .and_then(|_| fs::rename(&tmp, &path))
        {
            let _ = fs::remove_file(tmp);
            return Err(e.into());
        }
        Ok((result, true))
    }
}
