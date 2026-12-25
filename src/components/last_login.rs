use async_trait::async_trait;
use chrono::{DateTime, Local, TimeZone};
use humantime::format_duration;
use last_rs::{get_logins, Enter, Exit, LastError};
use serde::Deserialize;
use std::path::Path;
use std::time::Duration;
use termion::{color, style};
use thiserror::Error;
use time::error::ComponentRange as TimeComponentRangeError;
use time::error::Format as TimeFormatError;
use time::error::IndeterminateOffset as TimeIndeterminateOffsetError;
use time::error::InvalidFormatDescription as TimeInvalidFormatDescriptionError;
use time::OffsetDateTime;

use crate::command::{BetterCommand, BetterCommandError};
use crate::component::Component;
use crate::config::global_config::GlobalConfig;
use crate::constants::INDENT_WIDTH;
use crate::default_prepare;

#[derive(knus::Decode, Debug)]
pub struct User {
    #[knus(property)]
    pub username: String,
    #[knus(property)]
    pub num_logins: usize,
}

#[derive(knus::Decode, Debug)]
pub struct LastLogin {
    #[knus(children(name = "user"))]
    pub users: Vec<User>,
}

#[async_trait]
impl Component for LastLogin {
    async fn print(self: Box<Self>, global_config: &GlobalConfig, _width: Option<usize>) {
        self.print_or_error(global_config)
            .unwrap_or_else(|err| println!("Last login error: {err}"));
        println!();
    }
    default_prepare!();
}

#[derive(Error, Debug)]
pub enum LastLoginError {
    #[error(transparent)]
    BetterCommand(#[from] BetterCommandError),

    #[error(transparent)]
    ChronoParse(#[from] chrono::ParseError),

    #[error(transparent)]
    IO(#[from] std::io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error(transparent)]
    Last(#[from] LastError),

    #[error(transparent)]
    TimeComponentRange(#[from] TimeComponentRangeError),

    #[error(transparent)]
    TimeFormat(#[from] TimeFormatError),

    #[error(transparent)]
    TimeInvalidFormatDescription(#[from] TimeInvalidFormatDescriptionError),

    #[error(transparent)]
    TimeIndeterminateOffset(#[from] TimeIndeterminateOffsetError),
}

#[derive(Deserialize)]
struct WtmpdbEntry {
    user: String,
    tty: String,
    hostname: String,
    login: String,
    logout: String,
}

#[derive(Deserialize)]
struct WtmpdbOutput {
    entries: Vec<WtmpdbEntry>,
}

fn parse_wtmpdb_time(time: &str) -> Result<OffsetDateTime, LastLoginError> {
    let time = DateTime::parse_from_str(time, "%FT%T%z")?;
    Ok(OffsetDateTime::from_unix_timestamp(time.timestamp())?)
}

fn get_wtmpdb_logins() -> Result<Vec<Enter>, LastLoginError> {
    let output = BetterCommand::new("wtmpdb")
        .args(["last", "--json", "--time-format", "iso"])
        .check_status_and_get_output_string()?;
    let output: WtmpdbOutput = serde_json::from_str(&output)?;

    output
        .entries
        .into_iter()
        .map(|entry| {
            let login_time = parse_wtmpdb_time(&entry.login)?;
            let exit = match entry.logout.trim() {
                "crash" => Exit::Crash(login_time),
                logout => parse_wtmpdb_time(logout).map_or(Exit::StillLoggedIn, Exit::Logout),
            };

            Ok(Enter {
                user: entry.user,
                host: entry.hostname,
                line: entry.tty,
                login_time,
                exit,
            })
        })
        .collect()
}

fn format_entry(
    entry: &Enter,
    longest_location: usize,
    time_format: &str,
) -> Result<String, LastLoginError> {
    let location = format!("{:>width$}", entry.host, width = longest_location);
    let login_time = entry.login_time;

    let exit = match entry.exit {
        Exit::Logout(time) => {
            // Timezone does not matter here
            // Were taking the difference of two times with the same offset
            let delta_time = time - login_time;
            let delta_time = Duration::new((delta_time.whole_seconds() as u64 / 60) * 60, 0);
            format_duration(delta_time).to_string()
        }
        _ => {
            let (colour, message) = match entry.exit {
                Exit::StillLoggedIn => (color::Fg(color::Green).to_string(), "still logged in"),
                Exit::Crash(_) => (color::Fg(color::Yellow).to_string(), "crash"),
                Exit::Reboot(_) => (color::Fg(color::Yellow).to_string(), "down"),
                Exit::Logout(_) => unreachable!(),
            };
            format!("{}{}{}", colour, message, style::Reset)
        }
    };

    Ok(format!(
        "{indent}from {location} at {login_time} ({exit})",
        location = location,
        // There has to be a better way to go from a time OffsetDateTime to a
        // chrono DateTime
        login_time = Local
            .timestamp_opt(login_time.unix_timestamp(), 0)
            .unwrap()
            .format(time_format),
        exit = exit,
        indent = " ".repeat(2 * INDENT_WIDTH),
    ))
}

impl LastLogin {
    pub fn print_or_error(self, global_config: &GlobalConfig) -> Result<(), LastLoginError> {
        println!("Last Login:");

        let logins = if Path::new("/var/lib/wtmpdb/wtmp.db").exists() {
            get_wtmpdb_logins()?
        } else {
            // Limitation: utmp-rs (used by last-rs) rejects the entire wtmp file if any
            // record has a user name or host that is not valid UTF-8.
            get_logins("/var/log/wtmp")?
        };

        for User {
            username,
            num_logins,
        } in self.users
        {
            println!("{}{}:", " ".repeat(INDENT_WIDTH), username);
            let entries = logins
                .iter()
                .filter(|entry| entry.user == username)
                .take(num_logins)
                .collect::<Vec<&Enter>>();

            let longest_location = entries.iter().map(|entry| entry.host.len()).max();
            match longest_location {
                Some(longest_location) => {
                    let formatted_entries = entries.iter().map(|entry| {
                        format_entry(entry, longest_location, &global_config.time_format)
                    });
                    for entry in formatted_entries {
                        match entry {
                            Ok(x) => println!("{x}"),
                            Err(err) => println!("{err}"),
                        }
                    }
                }
                None => println!(
                    "{indent}{color}No logins found for `{username}'{reset}",
                    indent = " ".repeat(2 * INDENT_WIDTH),
                    username = username,
                    color = color::Fg(color::Red),
                    reset = style::Reset,
                ),
            }
        }

        Ok(())
    }
}
