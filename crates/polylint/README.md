# polylint

`polylint` is the `cargo binstall` entry point for [`poly`](https://github.com/polylint/polylint), a
universal polyglot linter and formatter.

```sh
cargo binstall polylint
```

Binstall downloads the prebuilt `poly` release archive for your platform; nothing is compiled. The
crate's own `poly` binary is a stub that points here, so `cargo install polylint` installs no working
CLI. Other install routes (Homebrew, npm, PyPI, the install script) are listed in the
[project README](https://github.com/polylint/polylint#installation).
