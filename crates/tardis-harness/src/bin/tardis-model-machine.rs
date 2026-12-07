//! The model machine as a program: give it the QEMU command line of the harness.
//!
//! See [`tardis_harness::model`]. It prints the serial stream on standard output and
//! exits with [`tardis_harness::model::HALT_EXIT_CODE`] after `HALT`.
use std::process::ExitCode;

use tardis_harness::model::{run, ModelConfig, ModelExit, HALT_EXIT_CODE};

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let outcome = ModelConfig::from_command_line(&args, |name| std::env::var(name).ok())
        .and_then(|config| run(&config, &mut std::io::stdout()));
    match outcome {
        Ok(ModelExit::Halted(_)) => ExitCode::from(HALT_EXIT_CODE),
        Ok(ModelExit::OutOfTicks) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("tardis-model-machine: {error:#}");
            ExitCode::from(2)
        }
    }
}
