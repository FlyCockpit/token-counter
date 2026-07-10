<a href="https://github.com/FlyCockpit/token-counter">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/header/graph.svg?title=token-counter&subtitle=Compare+token+usage+across+AI+coding+harnesses&logo=rust&theme=orange&size=wide&align=left&mode=dark">
    <img src="https://shieldcn.dev/header/graph.svg?title=token-counter&subtitle=Compare+token+usage+across+AI+coding+harnesses&logo=rust&theme=orange&size=wide&align=left&mode=light" alt="token-counter — compare token usage across AI coding harnesses">
  </picture>
</a>

<p align="center">
  <a href="Cargo.toml">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/version-0.1.0-f74c00.svg?variant=secondary&theme=orange&mode=dark">
      <img alt="version 0.1.0" src="https://shieldcn.dev/badge/version-0.1.0-f74c00.svg?variant=secondary&theme=orange&mode=light">
    </picture>
  </a>
  <a href="https://www.rust-lang.org/">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/Rust-1.85+-f74c00.svg?variant=secondary&theme=orange&logo=rust&mode=dark">
      <img alt="Rust 1.85 or newer" src="https://shieldcn.dev/badge/Rust-1.85+-f74c00.svg?variant=secondary&theme=orange&logo=rust&mode=light">
    </picture>
  </a>
  <a href="#how-it-works">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/API-OpenAI_compatible-f74c00.svg?variant=secondary&theme=orange&logo=openai&mode=dark">
      <img alt="OpenAI-compatible API" src="https://shieldcn.dev/badge/API-OpenAI_compatible-f74c00.svg?variant=secondary&theme=orange&logo=openai&mode=light">
    </picture>
  </a>
  <a href="https://openrouter.ai/docs/quickstart">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/provider-OpenRouter-f74c00.svg?variant=secondary&theme=orange&logo=openrouter&mode=dark">
      <img alt="OpenRouter provider" src="https://shieldcn.dev/badge/provider-OpenRouter-f74c00.svg?variant=secondary&theme=orange&logo=openrouter&mode=light">
    </picture>
  </a>
  <a href="#license">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="https://shieldcn.dev/badge/license-MIT_Apache-f74c00.svg?variant=secondary&theme=orange&mode=dark">
      <img alt="MIT or Apache 2.0 license" src="https://shieldcn.dev/badge/license-MIT_Apache-f74c00.svg?variant=secondary&theme=orange&mode=light">
    </picture>
  </a>
</p>

<p align="center">
  <strong>One upstream model. One local endpoint. A fair view of what each coding harness costs in tokens.</strong>
</p>

Different AI coding tools wrap the same model in different system prompts, tool
schemas, and conversation history. `token-counter` gives each harness its own
model alias, forwards every request to the same OpenRouter model, and shows the
resulting token usage side by side in a live terminal dashboard.

## Why token-counter?

- **Compare like with like.** Route several harnesses to one upstream model so
  the client, not the model, is the variable.
- **See the whole token bill.** Track input, cached input, output, and cache-write
  tokens for normal and streaming chat completions.
- **Keep existing clients.** Point any OpenAI-compatible chat client at the local
  `/v1` endpoint and use its assigned alias as the model ID.
- **Tune it live.** Add or remove aliases, switch models, fetch OpenRouter's model
  catalog, restart listeners, and save the setup from the TUI.
- **Keep the boundary local.** The proxy only accepts loopback listen addresses,
  and the OpenRouter credential is read from an environment variable rather than
  stored in the config file.

## Quick start

You need [Rust 1.85+](https://www.rust-lang.org/tools/install) and an
[OpenRouter API key](https://openrouter.ai/settings/keys).

```sh
export OPENROUTER_API_KEY="your-key"
cargo run --release
```

The bare command opens the dashboard and starts an OpenAI-compatible endpoint at
`http://127.0.0.1:7101/v1`.

Configure each harness with the same base URL and a different model alias:

| Harness | Base URL | Model ID |
| --- | --- | --- |
| OpenCode | `http://127.0.0.1:7101/v1` | `opencode` |
| Cockpit | `http://127.0.0.1:7101/v1` | `cockpit` |
| Any other client | `http://127.0.0.1:7101/v1` | add an alias with `a` |

The local endpoint does not require authentication. If a client insists on an
API key, give it any non-empty local placeholder; `token-counter` uses
`OPENROUTER_API_KEY` for the upstream request.

Send a request directly to verify the route:

```sh
curl http://127.0.0.1:7101/v1/chat/completions \
  -H 'Content-Type: application/json' \
  -d '{
    "model": "opencode",
    "messages": [{"role": "user", "content": "Say hello in five words."}]
  }'
```

## How it works

```mermaid
flowchart LR
    A["OpenCode<br/>model: opencode"] --> P
    B["Cockpit<br/>model: cockpit"] --> P
    C["Any harness<br/>model: your alias"] --> P
    P["token-counter<br/>127.0.0.1:7101/v1"] --> O["OpenRouter<br/>one selected model"]
    P -. "usage by alias" .-> T["Live TUI<br/>input · cached · output · cache write"]
```

For each request, the proxy:

1. checks that the requested model is a configured alias;
2. replaces that alias with the selected upstream model;
3. adds the alias as `session_id` when the client did not provide one;
4. requests usage data for streaming responses; and
5. attributes returned usage and request status to the alias in the dashboard.

The local server exposes:

| Endpoint | Purpose |
| --- | --- |
| `GET /healthz` | readiness check |
| `GET /v1/models` | configured aliases as model IDs |
| `POST /v1/chat/completions` | JSON and streaming chat completions |

## Dashboard controls

| Key | Action |
| --- | --- |
| `j` / `k`, arrows | select an alias |
| `m` | choose the upstream OpenRouter model |
| `f` | refresh model suggestions from OpenRouter |
| `a` / `d` | add or delete an alias |
| `s` | save the current setup |
| `r` | restart the proxy listener |
| `?` | open in-app help |
| `q`, `Ctrl-C` | quit |

## Configuration

Initialize a config file and print its platform-specific location:

```sh
cargo run -- config init
cargo run -- config path
```

A minimal setup looks like this:

```toml
default_setup = "default"

[openrouter]
api_key_env = "OPENROUTER_API_KEY"
base_url = "https://openrouter.ai/api/v1"

[setups.default]
provider = "open-router"
model = "qwen/qwen3.6-27b"
listen = "127.0.0.1:7101"

[[setups.default.aliases]]
name = "opencode"

[[setups.default.aliases]]
name = "cockpit"
```

You can keep multiple named setups in the same file and select one for
headless use:

```sh
cargo run --release -- serve --setup default
```

Without `--setup`, `serve` uses `default_setup`. It prints the endpoint and model
aliases, then runs until `Ctrl-C`.

## Install from source

```sh
cargo install --path .
token-counter
```

Shell completions are available for Bash, Elvish, Fish, PowerShell, and Zsh:

```sh
token-counter completions zsh > "${fpath[1]}/_token-counter"
```

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-targets --locked
cargo test --workspace --doc --locked
cargo xtask sync-docs --check
```

The implementation is split along the runtime boundaries:

```text
src/cli.rs          command-line shape
src/config.rs       saved setups and validation
src/openrouter.rs   upstream API client
src/proxy.rs        local OpenAI-compatible server and metrics
src/tui.rs          interactive dashboard
src/usage.rs        provider usage normalization
tests/cli.rs        black-box CLI behavior
```

See [AGENTS.md](AGENTS.md) for engineering conventions and
[CONTRIBUTING.md](CONTRIBUTING.md) for the pull request checklist.

## License

Licensed under either the [Apache License 2.0](LICENSE-APACHE) or the
[MIT license](LICENSE-MIT), at your option.
