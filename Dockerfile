# The telos-system-core image. It builds with no build argument from the tree of one commit and
# two named contexts: `contracts`, which holds the contract's JSON schemas, and `codex`, the
# install directory of the codex-cli the harness's host runs. It carries no label and no
# credential.

# The build stage compiles the binary against the contract's schemas.
FROM rust:1-bookworm AS build
COPY --from=contracts telos_contracts/schemas /opt/contracts/schemas
ENV CONTRACT_SCHEMAS=/opt/contracts/schemas
WORKDIR /src
# The dependencies first, in their own layer, so a change of the code rebuilds only the crate.
COPY Cargo.toml Cargo.lock build.rs ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
 && cargo build --release --locked && rm -rf src
COPY src src
RUN touch src/main.rs src/lib.rs && cargo build --release --locked

# The run stage: the binary, Dolt, the two agent tools, Playwright with Chromium and its browser
# tool, and curl.
# codex-cli is the host's, copied from the `codex` context; the image pins no version of it.
FROM node:22-bookworm-slim
ENV DEBIAN_FRONTEND=noninteractive PLAYWRIGHT_BROWSERS_PATH=/ms-playwright \
    NODE_PATH=/usr/local/lib/node_modules
RUN apt-get update \
 && apt-get install -y --no-install-recommends curl ca-certificates git jq \
 && rm -rf /var/lib/apt/lists/*
# The user `agent`, uid 1000, home `/home/agent`: the node image's `node` user, renamed. The
# login files are placed into the home before start; the image makes none of them. The
# workspace is where the agent works; `/var/lib/system` is the system's own state.
RUN usermod -l agent -d /home/agent -m node && groupmod -n agent node \
 && mkdir -p /workspace /var/lib/system \
 && chown agent:agent /workspace /var/lib/system
# Dolt, the store.
RUN curl -fsSL https://github.com/dolthub/dolt/releases/download/v2.3.5/dolt-linux-amd64.tar.gz \
    | tar -xz -C /tmp \
 && mv /tmp/dolt-linux-amd64/bin/dolt /usr/local/bin/dolt \
 && rm -rf /tmp/dolt-linux-amd64 \
 && dolt version
# claude-code; Playwright with its Chromium; and Playwright's browser tool, `@playwright/mcp`,
# the newest at this build, with no version pinned. The Chromium has two users: the agent, and
# the slot `agent_browser`, which starts it as `chromium` and drives it through the browser
# tool. The tool attaches to that running Chromium over the debugging protocol, so no second
# browser is downloaded for it. The layer ends with the tool's version, so the build log names it.
RUN npm install -g @anthropic-ai/claude-code playwright @playwright/mcp@latest \
 && npx playwright install --with-deps chromium \
 && chmod -R a+rX /ms-playwright \
 && ln -s /ms-playwright/chromium-*/chrome-linux*/chrome /usr/local/bin/chromium \
 && npm cache clean --force \
 && rm -rf /var/lib/apt/lists/* \
 && claude --version \
 && chromium --version \
 && playwright-mcp --version
# codex-cli, from the named context `codex`: the directory that holds `bin/codex`,
# `codex-package.json`, `codex-path`, and `codex-resources`, as the host installs it. The
# binary is static and finds the two directories beside itself.
COPY --from=codex . /opt/codex
RUN chmod -R a+rX /opt/codex \
 && ln -s /opt/codex/bin/codex /usr/local/bin/codex \
 && codex --version
COPY --from=build /src/target/release/telos-system-core /usr/local/bin/telos-system-core
COPY docker/start.sh /usr/local/bin/telos-system-core-start
RUN chmod +x /usr/local/bin/telos-system-core-start
ENTRYPOINT ["/usr/local/bin/telos-system-core-start"]
CMD ["serve"]
