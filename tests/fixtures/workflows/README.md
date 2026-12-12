# Live Dev Container fixtures

Each directory is a complete project. Copy one to a writable directory before starting a workspace. The Rust Cargo example has no external crates. The Dockerfile example copies `hello.rs` from the project root and compiles it into the image with `rustc`.

The lifecycle fixture uses the pinned Ubuntu image. Each hook records its name and working directory in `hook-trace` in the project. The create hook also writes a marker to a separate named volume. The live test reads that volume from a second container while the workspace is stopped and from the workspace after it resumes.

## Upstream inputs

The Ubuntu and Rust configurations come from the official [Dev Container template catalog](https://containers.dev/templates). Both templates have one active option, `imageVariant`. Their example Features, mounts, ports and hooks are comments. We retained the active project name, selected a supported option, removed comments, omitted optional CI workflows, and replaced the resolved tag with its multi-platform manifest digest. sshpod receives a generated configuration with no template placeholders.

| Project | Template source and option definition | Selected option | Resolved MCR tag | Pinned index digest |
| --- | --- | --- | --- | --- |
| Ubuntu | [src/ubuntu at 21724ab](https://github.com/devcontainers/templates/tree/21724ab04e0d7c580070c693f707105e33fc246c/src/ubuntu) | `noble` | `devcontainers/base:noble` | `sha256:88171bb581e19bbb45db77a16a3a5475e2f9ddce025b044c2e5a69a6a1e24fa1` |
| Rust | [src/rust at 21724ab](https://github.com/devcontainers/templates/tree/21724ab04e0d7c580070c693f707105e33fc246c/src/rust) | `trixie` | `devcontainers/rust:2-1-trixie` | `sha256:b7d424781c0e8b5b2897f0c57cb69a15675cc2bbd260be24dce6e0672914830e` |

In each upstream directory the source files are `.devcontainer/devcontainer.json` and `devcontainer-template.json`. The copied template license is in [LICENSE.templates](LICENSE.templates). The application sources and Dockerfile are sshpod test inputs. The Dockerfile uses the same pinned Rust image. Image family documentation was inspected at `devcontainers/images` commit `e8c3147b6ce93a744029b3dd860f2f34ba4e3c9b`. [Ubuntu image](https://github.com/devcontainers/images/tree/e8c3147b6ce93a744029b3dd860f2f34ba4e3c9b/src/base-ubuntu) · [Rust image](https://github.com/devcontainers/images/tree/e8c3147b6ce93a744029b3dd860f2f34ba4e3c9b/src/rust)

The local suite runs the configurations above unchanged except for the deliberate invalid-Dockerfile check, which restores the original before retrying. The loopback SSH suite adds an explicit workspace folder, a provider environment probe and a one-time hook that seeds a disposable container Git configuration for comparison.

## Feature installation

The `features` project starts from the Alpine 3.21 image pinned in its
configuration. It installs version 1.0.3 of the official example `color`
Feature from GHCR and selects its `green` option. The digest and upstream
CLI-generated lockfile pin the artifact. The source inspected was
[`devcontainers/feature-starter/src/color` at 67a45f0](https://github.com/devcontainers/feature-starter/tree/67a45f05bb47843fef96f53ab09eab04680f6d95/src/color).
The local `check-color` Feature is an sshpod fixture. Its installer checks
that the OCI Feature is already installed, receives an option containing
spaces, and writes a marker. It also defines an image environment variable.
The live tests exercise both frozen-lockfile and lockfile-free builds. The
frozen-lockfile test generates a Dockerfile from the same pinned Alpine image
and verifies the Dockerfile marker and the installed Feature in one container.

The `feature-runtime` project installs a local Feature on the same pinned
Alpine image. Its manifest requests `init` and the `no-new-privileges`
security option, which need no client approval. The live test confirms that
the created container runs with both.
