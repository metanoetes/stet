//! `stet-vaultd` — thin binary wrapper around [`stet_vault::v8::daemon`].

fn main() {
    std::process::exit(stet_vault::v8::daemon::run_from_env_and_args());
}
