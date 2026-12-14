use std::ffi::OsString;

use opencode_util::error;

use super::Context;
use crate::args::{AcpArgs, AuthArgs, AuthCommand, AuthLoginArgs, Cli, Command};
use crate::output::Exit;

/// Names the client `acp` in logs and in the server it starts (TS sets `OPENCODE_CLIENT` in the
/// handler). Runs before the logger and any other thread start.
#[allow(unsafe_code)]
pub fn before_logger(cli: &Cli) {
    if let Some(Command::Acp(args)) = &cli.command
        && !args.login
    {
        // SAFETY: called from `main` before the logger, signal, and runtime threads start.
        unsafe { std::env::set_var("OPENCODE_CLIENT", "acp") };
    }
}

pub fn run(context: &Context, args: &AcpArgs) -> error::Result<()> {
    if args.login {
        // TS runs the `auth login` handler with no target, method, or answers.
        let login = AuthLoginArgs { target: None, method: None, answer: Vec::new() };
        return super::auth::run(context, &AuthArgs { command: Some(AuthCommand::Login(login)) });
    }
    let print_logs = std::env::var("OPENCODE_PRINT_LOGS").as_deref() == Ok("1");
    // The private server is this binary's own native preview (`serve --stdio --port 0`):
    // no TypeScript binary is started, whatever OPENCODE_TS_BIN names.
    let exe = std::env::current_exe()?;
    let server_command = [exe.into_os_string(), "serve".into(), "--stdio".into(), "--port".into(), "0".into()];
    let server_command: Vec<OsString> = server_command.into_iter().collect();
    let failure = opencode_acp::run(&server_command, print_logs, crate::help::VERSION)?;
    let Some(failure) = failure else { return Ok(()) };
    eprintln!("opencode acp: {failure}");
    Err(Exit(1).into())
}
