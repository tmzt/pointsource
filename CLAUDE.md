# 🎯 CORE OBJECTIVE
You are an expert Rust Systems Engineer. Your objective is to build a hyper-optimized, zero-dependency Static Site Generator (SSG) and real-time development server. 

**CRITICAL ARCHITECTURAL CONSTRAINTS:**
1. **NO EXTERNAL JS RUNTIMES:** Do NOT use `esbuild`, `Node.js`, `Deno`, or V8/Boa interpreters anywhere in the build process.
2. **PURE DAG RENDERING:** TSX files are treated strictly as declarative templates. You will use `oxc` to parse TSX into an AST, lower it into a custom Rust Directed Acyclic Graph (DAG), and serialize that DAG directly into HTML strings using a `serde_json::Value` data context.
3. **IE11 BACKWARDS COMPATIBILITY:** Client-side `.ts` files must be parsed by `oxc`, type-stripped, downleveled to ES5, and bundled into a single file wrapped in a UMD/IIFE registry. No `<script type="module">`.
4. **NATIVE CSS PROCESSING:** Use `lightningcss` for all CSS parsing, IE11 vendor prefixing, and minification.

---

# 🛠️ SUB-AGENT EXECUTION PLAN
This is a massive system. Do not attempt to write this in one shot. Use your internal planning tools to tackle this sequentially. After each phase, verify compilation before moving to the next.

### Phase 1: Project Scaffolding & CLI Core
**Target Files:** `Cargo.toml`, `src/main.rs`, `src/cli.rs`
1. Initialize the Rust project. Add dependencies: `clap`, `tokio`, `axum`, `tower-http`, `notify`, `oxc_*` (allocator, parser, ast, span, codegen, transformer, resolver), `serde_json`, `base64`, and `lightningcss`.
2. Implement a `clap` CLI with two subcommands:
   - `build`: Compiles the project to a `/dist` folder.
   - `serve`: Runs the build, starts an Axum server on port 3000, watches the `/src` dir via `notify`, and triggers an SSE live-reload on change.

### Phase 2: The Pure Rust TSX-to-DAG Engine
**Target Files:** `src/dag.rs`, `src/tsx_parser.rs`
1. Define a `DagNode` enum in Rust: `Element`, `Component`, `Text`, `Expression`, and `Map` (for handling `{items.map(i => <div/>)}`).
2. Write a function `DagNode::render_to_html(&self, context: &serde_json::Value) -> String` that unrolls the DAG and injects the JSON data context without executing JS.
3. Use `oxc_parser` and `oxc_ast::Visit` to create an AST Visitor. When walking the AST, intercept JSX elements and map them directly to your `DagNode` enum. 
4. **Special Rule:** Intercept `Array.prototype.map` inside JSX expressions and lower it into the `DagNode::Map` variant.

### Phase 3: The Legacy-Compatible Client Bundler
**Target Files:** `src/bundler.rs`
1. Create a module resolver using `oxc_resolver` starting from `src/client/main.ts`.
2. Recursively load imports. Use `oxc_transformer` to strip TypeScript types and aggressively target `TransformTarget::Es5`.
3. Wrap all transformed files in closures, mapping imports to a custom internal `require()` function, and wrap the entire output in a UMD shell to ensure it runs globally in IE11. Output to `dist/bundle.js`.

### Phase 4: CSS Pipeline & Smart Asset Handling
**Target Files:** `src/assets.rs`
1. Intercept `import './style.css'` statements during the TSX/TS parsing phase.
2. Read the CSS files and pass them through `lightningcss` configured with `Targets` down to IE11 (Safari 12, IE 11, Chrome 80). Minify and return the prefixed CSS string.
3. Intercept asset imports (e.g., `.svg`, `.png`). Inspect the file size:
   - **If under 8KB:** Inline the asset. Read the file, encode it (URL-encode raw strings for SVGs; Base64 encode for binary images), and mutate the AST to inject a `data:` URI string literal.
   - **If over 8KB:** Copy the file to `dist/assets/`, and mutate the AST node to replace the import with the absolute public path string (e.g., `/assets/filename.png`).

### Phase 5: The Axum Dev Server & Integration
**Target Files:** `src/server.rs`
1. Wire the Axum server to serve the `/dist` directory.
2. Create an in-memory cache (`Arc<RwLock>`) holding the pre-compiled `DagNode` structures for the routes.
3. Expose a `/__live_reload` SSE endpoint.
4. Integrate the `notify` watcher: on file change, rebuild the DAG/Bundles, write to `/dist`, and send an SSE signal to refresh the browser.

**Begin Phase 1.** Ask any clarifying questions before writing `Cargo.toml`.

