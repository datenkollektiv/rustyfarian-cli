mod actions;
mod bench_http;
mod board;
mod bundle;
mod bundles;
mod cancel;
mod cli;
mod detect;
mod devices;
mod flash;
mod fleet;
mod host;
mod list;
mod monitor;
mod partitions;
mod portal;
mod proc;
mod ramdisk;
mod rollouts;
mod submit;
mod targets;
mod toolchain;
mod ui;
mod wave_cmd;

use std::process::ExitCode;

use clap::{CommandFactory as _, Parser};

use cli::{
    BoardCommand, BuildOpts, BundlesCommand, Cli, Command, FleetCommand, HostCommand,
    PortalCommand, RamdiskCommand, RolloutsCommand, TargetsCommand, WaveCommand,
};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => failure_exit(&err),
    }
}

/// The one place an error becomes an exit code. A `FleetError` carries its class (3 unreachable,
/// 4 credentials, 1 other); a `PortalError` its own (1, or 3 when the outcome is unknown); a
/// `targets::StoreError` (`--gopass`) is 2 for a refusal before any server call and 5 for a
/// token the server issued that gopass did not store; a broken pipe on stdout means the reader
/// left, which is no failure; everything else is 1. Usage errors (2) never get here: clap exits
/// for them.
fn failure_exit(err: &anyhow::Error) -> ExitCode {
    if reader_left(err) {
        return ExitCode::SUCCESS;
    }
    eprintln!("error: {err:#}");
    if let Some(e) = err.downcast_ref::<targets::StoreError>() {
        return ExitCode::from(e.exit_code());
    }
    if let Some(e) = err.downcast_ref::<portal::PortalError>() {
        return ExitCode::from(e.exit_code());
    }
    match err.downcast_ref::<fleet::FleetError>() {
        Some(e) => ExitCode::from(e.exit_code()),
        None => ExitCode::FAILURE,
    }
}

fn build_args(o: BuildOpts) -> flash::BuildArgs {
    flash::BuildArgs {
        name: o.name,
        features: o.features,
        no_default_features: o.no_default_features,
        chip: o.chip,
        target_dir: o.target_dir,
        stack: o.stack,
        release: o.release,
        build_std: o.build_std,
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let repo = cli.repo;
    match cli.command {
        Command::List => list::run(repo),
        Command::Detect(args) => detect::run(args, repo),
        Command::Host {
            command: HostCommand::Target,
        } => host::print_target().map(|()| ExitCode::SUCCESS),
        Command::Host {
            command: HostCommand::Ramdisk { command },
        } => match command {
            RamdiskCommand::Attach => ramdisk::attach().map(|()| ExitCode::SUCCESS),
            RamdiskCommand::Detach => ramdisk::detach().map(|()| ExitCode::SUCCESS),
            RamdiskCommand::Prune { days } => ramdisk::prune(days).map(|()| ExitCode::SUCCESS),
            RamdiskCommand::Mounted => Ok(ramdisk::mounted_exit()),
        },
        Command::Board {
            command: BoardCommand::Info,
        } => board::info(),
        Command::Board {
            command: BoardCommand::DeviceId { mac, prefix },
        } => board::device_id(mac.as_deref(), prefix.as_deref()),
        Command::Board {
            command:
                BoardCommand::Monitor {
                    port,
                    seconds,
                    output,
                    interactive,
                },
        } => monitor::monitor(monitor::MonitorArgs {
            port,
            seconds,
            output,
            interactive,
        }),
        Command::Board {
            command:
                BoardCommand::Flash {
                    build,
                    partition_table,
                    port,
                    bootloader,
                },
        } => flash::flash(flash::FlashArgs {
            build: build_args(build),
            partition_table,
            port,
            bootloader,
        }),
        Command::Board {
            command:
                BoardCommand::SaveImage {
                    build,
                    partition_table,
                    bootloader,
                    output,
                },
        } => flash::save_image(flash::SaveImageArgs {
            build: build_args(build),
            partition_table,
            bootloader,
            output,
        }),
        Command::Board {
            command:
                BoardCommand::ErasePart {
                    label,
                    chip,
                    partition_table,
                    port,
                    expect_offset,
                    expect_size,
                    dry_run,
                },
        } => board::erase_parts(board::ErasePartsArgs {
            label,
            chip,
            partition_table,
            port,
            expect: expect_offset.zip(expect_size),
            dry_run,
        }),
        Command::Board {
            command: BoardCommand::Build { build },
        } => flash::build_only(build_args(build)),
        Command::Fleet {
            command:
                FleetCommand::Bundle {
                    binary,
                    version,
                    device,
                    mgmt_url,
                    offline,
                    chip,
                    target_dir,
                    flash_size,
                },
        } => bundle::bundle(bundle::BundleArgs {
            binary,
            version,
            device,
            mgmt_url,
            offline,
            chip,
            target_dir,
            flash_size,
        }),
        Command::Fleet {
            command:
                FleetCommand::NextVersion {
                    binary,
                    device,
                    mgmt_url,
                },
        } => fleet::next_version(fleet::NextVersionArgs {
            binary,
            device,
            mgmt_url,
        }),
        Command::Fleet {
            command:
                FleetCommand::Devices {
                    watch,
                    details,
                    json,
                    mgmt_url,
                },
        } => devices::devices(devices::DevicesArgs {
            json,
            mgmt_url,
            watch,
            details,
        }),
        Command::Fleet {
            command:
                FleetCommand::Actions {
                    device,
                    action,
                    json,
                    mgmt_url,
                },
        } => actions::actions(actions::ActionsArgs {
            device,
            action,
            json,
            mgmt_url,
        }),
        Command::Fleet {
            command:
                FleetCommand::Bundles {
                    command: None,
                    json,
                    deleted,
                    mgmt_url,
                },
        } => bundles::list(bundles::ListArgs {
            json,
            deleted,
            mgmt_url,
        }),
        Command::Fleet {
            command:
                FleetCommand::Bundles {
                    command:
                        Some(BundlesCommand::Push {
                            image,
                            target,
                            generic: _,
                            mgmt_url,
                        }),
                    ..
                },
        } => {
            if target
                .as_deref()
                .is_some_and(|id| !fleet::valid_controller_id(id))
            {
                // A usage error (exit 2) that does not echo the value.
                Cli::command()
                    .error(
                        clap::error::ErrorKind::ValueValidation,
                        "--target is not a valid controller id",
                    )
                    .exit();
            }
            bundles::push(bundles::PushArgs {
                image,
                target,
                mgmt_url,
            })
        }
        Command::Fleet {
            command:
                FleetCommand::Bundles {
                    command:
                        Some(BundlesCommand::Delete {
                            id,
                            confirm,
                            mgmt_url,
                        }),
                    ..
                },
        } => bundles::delete(bundles::DeleteArgs {
            id,
            confirm,
            mgmt_url,
        }),
        Command::Fleet {
            command:
                FleetCommand::Targets {
                    command:
                        TargetsCommand::Create {
                            id,
                            gopass,
                            mgmt_url,
                        },
                },
        } => targets::create(targets::CreateArgs {
            id,
            gopass,
            mgmt_url,
        }),
        Command::Fleet {
            command:
                FleetCommand::Targets {
                    command:
                        TargetsCommand::Rotate {
                            id,
                            confirm,
                            open_action,
                            gopass,
                            mgmt_url,
                        },
                },
        } => targets::rotate(targets::RotateArgs {
            id,
            confirm,
            open_action,
            gopass,
            mgmt_url,
        }),
        Command::Fleet {
            command:
                FleetCommand::Assign {
                    bundle_id,
                    target,
                    confirm,
                    json,
                    mgmt_url,
                },
        } => bundles::assign(bundles::AssignArgs {
            bundle_id,
            target,
            confirm,
            json,
            mgmt_url,
        }),
        Command::Fleet {
            command:
                FleetCommand::Cancel {
                    device,
                    action,
                    confirm,
                    mgmt_url,
                },
        } => cancel::cancel(cancel::CancelArgs {
            device,
            action,
            confirm,
            mgmt_url,
        }),
        Command::Fleet {
            command: FleetCommand::Rollouts { command },
        } => match command {
            RolloutsCommand::List { json, mgmt_url } => {
                rollouts::list(rollouts::ListArgs { json, mgmt_url })
            }
            RolloutsCommand::Show { id, mgmt_url } => {
                rollouts::show(rollouts::ShowArgs { id, mgmt_url })
            }
            RolloutsCommand::Create {
                name,
                bundle,
                groups,
                success_threshold,
                error_threshold,
                success_action,
                canary_success_action,
                confirm,
                mgmt_url,
            } => rollouts::create::create(rollouts::create::CreateArgs {
                name,
                bundle,
                groups,
                success_threshold,
                error_threshold,
                success_action,
                canary_success_action,
                confirm,
                mgmt_url,
            }),
            RolloutsCommand::Start {
                id,
                confirm,
                mgmt_url,
            } => rollouts::control::start(rollouts::control::StartArgs {
                id,
                confirm,
                mgmt_url,
            }),
            RolloutsCommand::Pause { id, mgmt_url } => {
                rollouts::control::pause(rollouts::control::PauseArgs { id, mgmt_url })
            }
            RolloutsCommand::Resume {
                id,
                confirm,
                mgmt_url,
            } => rollouts::control::resume(rollouts::control::ResumeArgs {
                id,
                confirm,
                mgmt_url,
            }),
        },
        Command::Submit(args) => {
            let Some(bench) =
                submit::bench_url(args.bench.clone(), std::env::var_os(submit::ENV_URL))
            else {
                // A usage error (exit 2), as the Python client's parser makes it.
                Cli::command()
                    .error(
                        clap::error::ErrorKind::MissingRequiredArgument,
                        format!("--bench URL is required, or set ${}", submit::ENV_URL),
                    )
                    .exit();
            };
            submit::run(args, &bench, repo)
        }
        Command::Wave {
            command: WaveCommand::Check(args),
        } => wave_cmd::check(args, repo),
        Command::Wave {
            command: WaveCommand::Canary(args),
        } => wave_cmd::canary(args),
        Command::Portal {
            command: PortalCommand::Open(args),
        } => portal::open(args),
        Command::Portal {
            command: PortalCommand::Submit(args),
        } => portal::submit(args),
        Command::Portal {
            command: PortalCommand::Psk(args),
        } => portal::run_psk(args),
        other => anyhow::bail!("{} is not implemented yet", other.name()),
    }
}

/// True only for a failed write to stdout (marked `fleet::StdoutWrite`) whose cause is a broken
/// pipe: the reader left. A broken pipe from anywhere else is a real failure.
fn reader_left(err: &anyhow::Error) -> bool {
    err.downcast_ref::<fleet::StdoutWrite>().is_some()
        && err
            .root_cause()
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::BrokenPipe)
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context as _;
    use std::io::{Error, ErrorKind};

    #[test]
    fn a_broken_pipe_ends_quietly_only_when_it_is_the_stdout_write() {
        let pipe = || Error::from(ErrorKind::BrokenPipe);
        let on_stdout = Err::<(), _>(pipe())
            .context(fleet::StdoutWrite("failed to write to stdout"))
            .expect_err("error");
        assert!(reader_left(&on_stdout));
        let elsewhere = Err::<(), _>(pipe())
            .context("failed to write to a child process")
            .expect_err("error");
        assert!(!reader_left(&elsewhere));
        let other_stdout_failure = Err::<(), _>(Error::from(ErrorKind::PermissionDenied))
            .context(fleet::StdoutWrite("failed to write to stdout"))
            .expect_err("error");
        assert!(!reader_left(&other_stdout_failure));
    }
}
