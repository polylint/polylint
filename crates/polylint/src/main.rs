//! Stub `poly` binary of the `polylint` crate: the real CLI ships as a release archive that
//! `cargo binstall polylint` installs, so building this crate from source yields only guidance.

use std::process::ExitCode;

const GUIDANCE: &str = "\
This `poly` is a stub: the `polylint` crate only carries the metadata `cargo binstall` needs.
Install the real CLI with one of:
  cargo binstall --force polylint
  brew install polylint/tap/polylint
  curl -fsSL https://raw.githubusercontent.com/polylint/polylint/main/install.sh | sh
or download a release archive from https://github.com/polylint/polylint/releases";

fn main() -> ExitCode {
    eprintln!("{GUIDANCE}");
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guidance_forces_binstall_over_the_installed_stub() {
        assert!(GUIDANCE.contains("cargo binstall --force polylint"), "{GUIDANCE}");
    }
}
