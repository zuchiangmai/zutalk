//! True Rust `syn` AST architectural and codebase-garden gates with actionable `Fix:` guidance.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use syn::visit::{self, Visit};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("core crate lives inside workspace root")
        .to_path_buf()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

fn allowed_layer_map() -> BTreeMap<&'static str, BTreeSet<&'static str>> {
    let rows: &[(&str, &[&str])] = &[
        ("rt", &[]),
        ("capture", &["rt"]),
        ("id", &["rt", "capture"]),
        ("live", &["rt", "capture", "id"]),
        ("record", &["rt", "capture", "live", "id"]),
        ("knowledge", &["rt", "live", "record"]),
        ("ai", &["rt", "capture", "live", "id", "record", "knowledge"]),
        ("out", &["rt", "capture", "live", "id", "record", "ai"]),
        ("view", &["rt", "capture", "live", "record", "knowledge", "out"]),
        ("app", &["rt", "capture", "live", "id", "record", "knowledge", "ai", "out", "view"]),
    ];
    let mut map = BTreeMap::new();
    for &(layer, deps) in rows {
        let mut set: BTreeSet<&'static str> = deps.iter().copied().collect();
        set.insert(layer);
        map.insert(layer, set);
    }
    map
}

fn flatten_use_tree(
    prefix: &mut Vec<(String, usize)>,
    tree: &syn::UseTree,
    out: &mut Vec<(Vec<String>, Option<String>, usize, bool)>,
) {
    match tree {
        syn::UseTree::Path(p) => {
            let line = p.ident.span().start().line;
            prefix.push((p.ident.to_string(), line));
            flatten_use_tree(prefix, &p.tree, out);
            prefix.pop();
        }
        syn::UseTree::Name(n) => {
            let line = n.ident.span().start().line;
            let mut full: Vec<String> = prefix.iter().map(|(s, _)| s.clone()).collect();
            full.push(n.ident.to_string());
            out.push((full, None, line, false));
        }
        syn::UseTree::Rename(r) => {
            let line = r.ident.span().start().line;
            let mut full: Vec<String> = prefix.iter().map(|(s, _)| s.clone()).collect();
            full.push(r.ident.to_string());
            out.push((full, Some(r.rename.to_string()), line, false));
        }
        syn::UseTree::Glob(_) => {
            let line = prefix.last().map_or(1, |(_, l)| *l);
            let full: Vec<String> = prefix.iter().map(|(s, _)| s.clone()).collect();
            out.push((full, None, line, false));
        }
        syn::UseTree::Group(g) => {
            let is_crate_root_group = prefix.len() == 1 && prefix[0].0 == "crate";
            if is_crate_root_group {
                let line = prefix[0].1;
                out.push((vec!["crate".into()], None, line, true));
            }
            for item in &g.items {
                flatten_use_tree(prefix, item, out);
            }
        }
    }
}

fn path_segments(path: &syn::Path) -> (Vec<String>, usize) {
    let mut segs = Vec::with_capacity(path.segments.len());
    let mut line = 1;
    for (idx, seg) in path.segments.iter().enumerate() {
        if idx == 0 {
            line = seg.ident.span().start().line;
        }
        segs.push(seg.ident.to_string());
    }
    (segs, line)
}

fn meta_excludes_macos(meta: &syn::Meta) -> bool {
    match meta {
        syn::Meta::NameValue(nv) if nv.path.is_ident("target_os") => {
            matches!(
                &nv.value,
                syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(s), .. }) if s.value() != "macos"
            )
        }
        syn::Meta::List(list) if list.path.is_ident("not") => {
            list.parse_args::<syn::Meta>().is_ok_and(|inner| {
                matches!(
                    inner,
                    syn::Meta::NameValue(nv)
                        if nv.path.is_ident("target_os")
                            && matches!(
                                &nv.value,
                                syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(s), .. })
                                    if s.value() == "macos"
                            )
                )
            })
        }
        syn::Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .is_ok_and(|items| items.iter().any(meta_excludes_macos)),
        _ => false,
    }
}

fn attrs_exclude_macos(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr.parse_args::<syn::Meta>().is_ok_and(|meta| meta_excludes_macos(&meta))
    })
}

fn item_attrs(item: &syn::Item) -> &[syn::Attribute] {
    match item {
        syn::Item::Const(i) => &i.attrs,
        syn::Item::Enum(i) => &i.attrs,
        syn::Item::Fn(i) => &i.attrs,
        syn::Item::Impl(i) => &i.attrs,
        syn::Item::Macro(i) => &i.attrs,
        syn::Item::Mod(i) => &i.attrs,
        syn::Item::Static(i) => &i.attrs,
        syn::Item::Struct(i) => &i.attrs,
        syn::Item::Trait(i) => &i.attrs,
        syn::Item::Type(i) => &i.attrs,
        syn::Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

fn impl_item_attrs(item: &syn::ImplItem) -> &[syn::Attribute] {
    match item {
        syn::ImplItem::Const(i) => &i.attrs,
        syn::ImplItem::Fn(i) => &i.attrs,
        syn::ImplItem::Type(i) => &i.attrs,
        syn::ImplItem::Macro(i) => &i.attrs,
        _ => &[],
    }
}

fn expr_attrs(expr: &syn::Expr) -> &[syn::Attribute] {
    match expr {
        syn::Expr::Block(e) => &e.attrs,
        syn::Expr::Call(e) => &e.attrs,
        syn::Expr::MethodCall(e) => &e.attrs,
        syn::Expr::If(e) => &e.attrs,
        syn::Expr::Match(e) => &e.attrs,
        syn::Expr::Assign(e) => &e.attrs,
        syn::Expr::Binary(e) => &e.attrs,
        syn::Expr::Let(e) => &e.attrs,
        syn::Expr::Return(e) => &e.attrs,
        _ => &[],
    }
}

/// Check a Rust source file against AST architectural rules for its repository-relative path.
pub fn check_rust_ast(rel_path: &str, src: &str) -> Vec<String> {
    let parsed = match syn::parse_file(src) {
        Ok(f) => f,
        Err(err) => {
            return vec![format!(
                "{rel_path}:{}: syntax error: {err} — Fix: ensure valid Rust syntax before running gates",
                err.span().start().line
            )];
        }
    };

    let mut visitor = GateVisitor::new(rel_path);
    visitor.visit_file(&parsed);
    visitor.finish()
}

struct GateVisitor<'a> {
    rel_path: &'a str,
    core_layer: Option<String>,
    layers: BTreeMap<&'static str, BTreeSet<&'static str>>,
    channel_fn_aliases: BTreeMap<String, String>,
    channel_type_aliases: BTreeMap<String, String>,
    ring_aliases: BTreeSet<String>,
    spawn_fn_aliases: BTreeMap<String, String>,
    spawn_type_aliases: BTreeMap<String, String>,
    http_client_aliases: BTreeSet<String>,
    hub_awaits: Vec<usize>,
    non_macos_cfg_depth: usize,
    problems: Vec<String>,
}

impl<'a> GateVisitor<'a> {
    fn new(rel_path: &'a str) -> Self {
        let layers = allowed_layer_map();
        let core_layer = rel_path.strip_prefix("core/src/").and_then(|rest| {
            let name = rest.split(['/', '.']).next().unwrap_or("");
            layers.contains_key(name).then(|| name.to_string())
        });
        let mut http_client_aliases = BTreeSet::new();
        http_client_aliases.insert("Client".to_string());
        let mut ring_aliases = BTreeSet::new();
        ring_aliases.insert("RingBuffer".to_string());

        Self {
            rel_path,
            core_layer,
            layers,
            channel_fn_aliases: BTreeMap::new(),
            channel_type_aliases: BTreeMap::new(),
            ring_aliases,
            spawn_fn_aliases: BTreeMap::new(),
            spawn_type_aliases: BTreeMap::new(),
            http_client_aliases,
            hub_awaits: Vec::new(),
            non_macos_cfg_depth: 0,
            problems: Vec::new(),
        }
    }

    fn checks_bounded_and_spawn(&self) -> bool {
        self.rel_path.starts_with("core/src/")
            || self.rel_path.starts_with("app/src/")
            || self.rel_path.starts_with("server/src/")
    }

    fn checks_http(&self) -> bool {
        (self.rel_path.starts_with("core/src/") || self.rel_path.starts_with("app/src/"))
            && self.rel_path != "core/src/rt/http.rs"
    }

    fn is_hub(&self) -> bool {
        self.rel_path == "core/src/app/hub.rs"
    }

    fn is_shell(&self) -> bool {
        self.rel_path.starts_with("app/src/")
    }

    fn check_layer_segments(&mut self, segs: &[String], line: usize) {
        let Some(layer) = self.core_layer.as_deref() else {
            return;
        };
        if segs.len() >= 2 && segs[0] == "super" && segs[1] == "super" {
            self.problems.push(format!(
                "{}:{line}: super::super:: reaches past its layer — Fix: import explicitly via crate::<layer>::...",
                self.rel_path
            ));
            return;
        }
        if segs.len() >= 2 && segs[0] == "crate" {
            let target = segs[1].as_str();
            let Some(allowed) = self.layers.get(layer) else {
                return;
            };
            if !self.layers.contains_key(target) {
                self.problems.push(format!(
                    "{}:{line}: crate::{target} is not a registered core layer — Fix: keep core modules inside the layer table in scripts/build/rules/layers.sh",
                    self.rel_path
                ));
            } else if !allowed.contains(target) {
                self.problems.push(format!(
                    "{}:{line}: layer `{layer}` may not depend on `crate::{target}` — Fix: invert the dependency via a port/value in a lower layer (see scripts/build/rules/layers.sh)",
                    self.rel_path
                ));
            }
        }
    }

    fn check_path_rules(&mut self, segs: &[String], line: usize, is_call: bool) {
        self.check_layer_segments(segs, line);
        let n = segs.len();
        if n == 0 {
            return;
        }
        let last = segs[n - 1].as_str();
        let prev = if n >= 2 { Some(segs[n - 2].as_str()) } else { None };

        if self.checks_bounded_and_spawn() && self.rel_path != "core/src/rt/queue.rs" {
            let raw_chan_call = is_call
                && ((last == "channel" && matches!(prev, Some("mpsc" | "broadcast")))
                    || last == "sync_channel"
                    || last == "unbounded_channel"
                    || self.channel_fn_aliases.contains_key(last));
            let banned_unbounded_type =
                matches!(last, "unbounded_channel" | "UnboundedSender" | "UnboundedReceiver")
                    || self.channel_type_aliases.contains_key(last);
            if raw_chan_call || banned_unbounded_type {
                self.problems.push(format!(
                    "{}:{line}: channel primitive `{}` used outside core/src/rt/queue.rs — Fix: build bounded queues via rt::queue::{{bounded, threads, fanout}} with an explicit Full policy",
                    self.rel_path,
                    segs.join("::")
                ));
            }
        }

        if self.checks_bounded_and_spawn()
            && self.rel_path != "core/src/capture/audio.rs"
            && is_call
            && last == "new"
            && prev.is_some_and(|p| self.ring_aliases.contains(p))
        {
            self.problems.push(format!(
                "{}:{line}: RingBuffer::new used outside core/src/capture/audio.rs — Fix: keep SPSC audio ring buffer construction inside capture::audio",
                self.rel_path
            ));
        }

        if self.checks_bounded_and_spawn() && self.rel_path != "core/src/rt/supervise.rs" {
            let raw_spawn_call = is_call
                && ((last == "spawn"
                    && matches!(prev, Some("tokio" | "task" | "thread" | "async_runtime")))
                    || matches!(last, "spawn_blocking" | "spawn_local")
                    || self.spawn_fn_aliases.contains_key(last));
            let raw_spawn_type = last == "JoinSet"
                || (last == "Builder" && prev == Some("thread"))
                || self.spawn_type_aliases.contains_key(last);
            if raw_spawn_call || raw_spawn_type {
                self.problems.push(format!(
                    "{}:{line}: unsupervised task/thread `{}` outside core/src/rt/supervise.rs — Fix: spawn tasks through rt::supervise so every task has an owner, name, and watermark",
                    self.rel_path,
                    segs.join("::")
                ));
            }
        }

        if self.checks_http()
            && is_call
            && matches!(last, "new" | "builder")
            && prev.is_some_and(|p| self.http_client_aliases.contains(p))
        {
            let explicit_non_http = n >= 3
                && segs[0] != "reqwest"
                && prev == Some("Client")
                && !segs.iter().any(|s| s == "reqwest" || s == "http");
            if !explicit_non_http {
                self.problems.push(format!(
                    "{}:{line}: HTTP client `{}` built outside core/src/rt/http.rs — Fix: construct outbound HTTP clients via core/src/rt/http.rs so connect_timeout and read_timeout are bounded",
                    self.rel_path,
                    segs.join("::")
                ));
            }
        }

        if self.is_hub() {
            let joined = segs.join("::");
            let bad_hub = segs
                .iter()
                .any(|s| matches!(s.as_str(), "fs" | "reqwest" | "Shelf" | "spawn_blocking"))
                || prev == Some("File")
                || prev == Some("tape")
                || (prev == Some("audio") && last == "devices")
                || (prev == Some("tokio") && last == "spawn")
                || (prev == Some("keys")
                    && is_call
                    && last.chars().next().is_some_and(|c| c.is_ascii_lowercase()));
            if bad_hub {
                self.problems.push(format!(
                    "{}:{line}: forbidden IO/spawn symbol `{joined}` in hub — Fix: keep core/src/app/hub.rs a pure mailbox state machine and move IO/spawning to core.rs or ports",
                    self.rel_path
                ));
            }
        }

        if self.is_shell() && matches!(last, "Mutex" | "RwLock" | "block_on") {
            self.problems.push(format!(
                "{}:{line}: blocking primitive `{last}` forbidden in shell — Fix: keep app/src lock-free and async; send commands/queries over the non-blocking core bus",
                self.rel_path
            ));
        }
    }

    fn finish(mut self) -> Vec<String> {
        if self.is_hub() && self.hub_awaits.len() > 1 {
            let second = self.hub_awaits[1];
            let list = self.hub_awaits.iter().map(usize::to_string).collect::<Vec<_>>().join(", ");
            self.problems.push(format!(
                "{}:{second}: hub has {} `.await` expressions (lines {list}), maximum is 1 (mailbox recv) — Fix: move async IO out of hub.rs into supervised port tasks",
                self.rel_path,
                self.hub_awaits.len()
            ));
        }
        self.problems
    }
}

impl<'ast> Visit<'ast> for GateVisitor<'_> {
    fn visit_item(&mut self, item: &'ast syn::Item) {
        let guarded = attrs_exclude_macos(item_attrs(item));
        if guarded {
            self.non_macos_cfg_depth += 1;
        }
        visit::visit_item(self, item);
        if guarded {
            self.non_macos_cfg_depth -= 1;
        }
    }

    fn visit_impl_item(&mut self, item: &'ast syn::ImplItem) {
        let guarded = attrs_exclude_macos(impl_item_attrs(item));
        if guarded {
            self.non_macos_cfg_depth += 1;
        }
        visit::visit_impl_item(self, item);
        if guarded {
            self.non_macos_cfg_depth -= 1;
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        let guarded = attrs_exclude_macos(&arm.attrs);
        if guarded {
            self.non_macos_cfg_depth += 1;
        }
        visit::visit_arm(self, arm);
        if guarded {
            self.non_macos_cfg_depth -= 1;
        }
    }

    fn visit_stmt(&mut self, stmt: &'ast syn::Stmt) {
        let attrs: &[syn::Attribute] = match stmt {
            syn::Stmt::Local(l) => &l.attrs,
            syn::Stmt::Macro(m) => &m.attrs,
            _ => &[],
        };
        let guarded = attrs_exclude_macos(attrs);
        if guarded {
            self.non_macos_cfg_depth += 1;
        }
        visit::visit_stmt(self, stmt);
        if guarded {
            self.non_macos_cfg_depth -= 1;
        }
    }

    fn visit_expr(&mut self, expr: &'ast syn::Expr) {
        let guarded = attrs_exclude_macos(expr_attrs(expr));
        if guarded {
            self.non_macos_cfg_depth += 1;
        }
        visit::visit_expr(self, expr);
        if guarded {
            self.non_macos_cfg_depth -= 1;
        }
    }

    fn visit_attribute(&mut self, attr: &'ast syn::Attribute) {
        if attr.path().is_ident("allow") {
            let _ = attr.parse_nested_meta(|meta| { // dropped: syntax errors inside attributes are ignored after parse_file
                if meta.path.is_ident("dead_code") || meta.path.is_ident("unused_imports") {
                    let line = meta.path.segments.first().map_or(1, |s| s.ident.span().start().line);
                    let ident = meta.path.get_ident().map(ToString::to_string).unwrap_or_default();
                    self.problems.push(format!(
                        "{}:{line}: #[allow({ident})] is forbidden — Fix: prune unused code/imports instead of silencing dead-code checks",
                        self.rel_path
                    ));
                }
                Ok(())
            });
        }
        visit::visit_attribute(self, attr);
    }

    fn visit_item_use(&mut self, item: &'ast syn::ItemUse) {
        let mut prefix = Vec::new();
        let mut flat = Vec::new();
        flatten_use_tree(&mut prefix, &item.tree, &mut flat);
        for (segs, rename, line, crate_group) in flat {
            if crate_group && self.core_layer.is_some() {
                self.problems.push(format!(
                    "{}:{line}: grouped `use crate::{{...}}` hides layer boundaries — Fix: write one `use crate::<layer>::...;` per layer",
                    self.rel_path
                ));
            }
            self.check_layer_segments(&segs, line);
            if let Some(last) = segs.last().cloned() {
                let local = rename.unwrap_or_else(|| last.clone());
                let prev = if segs.len() >= 2 { Some(segs[segs.len() - 2].as_str()) } else { None };
                if (last == "channel" && matches!(prev, Some("mpsc" | "broadcast")))
                    || matches!(last.as_str(), "sync_channel" | "unbounded_channel")
                {
                    self.channel_fn_aliases.insert(local.clone(), segs.join("::"));
                }
                if matches!(last.as_str(), "UnboundedSender" | "UnboundedReceiver") {
                    self.channel_type_aliases.insert(local.clone(), segs.join("::"));
                }
                if last == "RingBuffer" {
                    self.ring_aliases.insert(local.clone());
                }
                if (last == "spawn"
                    && matches!(prev, Some("tokio" | "task" | "thread" | "async_runtime")))
                    || matches!(last.as_str(), "spawn_blocking" | "spawn_local")
                {
                    self.spawn_fn_aliases.insert(local.clone(), segs.join("::"));
                }
                if last == "JoinSet" || (last == "Builder" && prev == Some("thread")) {
                    self.spawn_type_aliases.insert(local.clone(), segs.join("::"));
                }
                if last == "Client" && segs.first().is_some_and(|s| s == "reqwest") {
                    self.http_client_aliases.insert(local);
                }
            }
        }
        visit::visit_item_use(self, item);
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if self.is_shell() {
            let is_tauri_cmd = item.attrs.iter().any(|attr| {
                let segs = &attr.path().segments;
                (segs.len() == 2 && segs[0].ident == "tauri" && segs[1].ident == "command")
                    || (segs.len() == 1 && segs[0].ident == "command")
            });
            if is_tauri_cmd && item.sig.asyncness.is_none() {
                let line = item.sig.ident.span().start().line;
                self.problems.push(format!(
                    "{}:{line}: #[tauri::command] `{}` must be `async fn` — Fix: change `fn {}` to `async fn {}` so Tauri never blocks the main UI thread",
                    self.rel_path, item.sig.ident, item.sig.ident, item.sig.ident
                ));
            }
        }
        visit::visit_item_fn(self, item);
    }

    fn visit_expr_call(&mut self, expr: &'ast syn::ExprCall) {
        if let syn::Expr::Path(ep) = &*expr.func {
            let (segs, line) = path_segments(&ep.path);
            self.check_path_rules(&segs, line, true);
        }
        visit::visit_expr_call(self, expr);
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        let (segs, line) = path_segments(&expr.path);
        self.check_path_rules(&segs, line, false);
        visit::visit_expr_path(self, expr);
    }

    fn visit_type_path(&mut self, ty: &'ast syn::TypePath) {
        let (segs, line) = path_segments(&ty.path);
        self.check_path_rules(&segs, line, false);
        visit::visit_type_path(self, ty);
    }

    fn visit_expr_method_call(&mut self, expr: &'ast syn::ExprMethodCall) {
        let name = expr.method.to_string();
        let line = expr.method.span().start().line;
        if self.is_hub() && matches!(name.as_str(), "spawn" | "blocking" | "keep") {
            self.problems.push(format!(
                "{}:{line}: forbidden method `.{name}()` in hub — Fix: start tasks and retries in core/src/app/core.rs via rt::supervise",
                self.rel_path
            ));
        }
        if self.is_shell()
            && matches!(
                name.as_str(),
                "lock"
                    | "block_on"
                    | "is_visible"
                    | "is_focused"
                    | "is_minimized"
                    | "is_maximized"
                    | "inner_size"
                    | "outer_size"
                    | "inner_position"
                    | "outer_position"
                    | "scale_factor"
                    | "current_monitor"
                    | "primary_monitor"
                    | "available_monitors"
            )
        {
            self.problems.push(format!(
                "{}:{line}: blocking shell call `.{name}()` forbidden in app/src — Fix: avoid main-thread window queries and synchronous locks in shell code",
                self.rel_path
            ));
        }
        if self.is_shell()
            && self.non_macos_cfg_depth == 0
            && matches!(
                name.as_str(),
                "set_visible_on_all_workspaces" | "set_always_on_top" | "set_fullscreen"
            )
        {
            self.problems.push(format!(
                "{}:{line}: unguarded `.{name}()` in app/src mutates NSWindow collectionBehavior via tao bitwise-OR and aborts AppKit on macOS — Fix: guard `.{name}()` with #[cfg(not(target_os = \"macos\"))] and set NSWindow level + collectionBehavior atomically via apply_macos_caption_policy_on_main",
                self.rel_path
            ));
        }
        visit::visit_expr_method_call(self, expr);
    }

    fn visit_expr_await(&mut self, expr: &'ast syn::ExprAwait) {
        if self.is_hub() {
            self.hub_awaits.push(expr.await_token.span.start().line);
        }
        visit::visit_expr_await(self, expr);
    }
}

#[test]
fn workspace_sources_pass_true_syn_ast_gates() {
    let root = repo_root();
    let mut files = Vec::new();
    for dir in ["core/src", "app/src", "server/src", "log/src", "zu/src"] {
        collect_rs_files(&root.join(dir), &mut files);
    }
    assert!(!files.is_empty());

    let mut all_problems = Vec::new();
    for path in files {
        let rel =
            path.strip_prefix(&root).expect("under root").to_string_lossy().replace('\\', "/");
        let src = fs::read_to_string(&path).expect("readable source file");
        all_problems.extend(check_rust_ast(&rel, &src));
    }
    assert!(all_problems.is_empty(), "Rust AST gate violations:\n{}", all_problems.join("\n"));
}

#[test]
fn syn_ast_catches_aliased_channels_spawns_http_sync_commands_macos_window_ops_and_dead_code_allows()
 {
    let aliased_channel = r#"
        use tokio::sync::mpsc::channel as make_chan;
        pub fn bad() {
            let _ = make_chan::<u8>(8);
        }
    "#;
    let p1 = check_rust_ast("core/src/live/bad.rs", aliased_channel);
    assert!(p1.iter().any(|m| m.contains("queue.rs") && m.contains("Fix:")), "{p1:?}");

    let aliased_spawn = r#"
        use tokio::task::spawn_blocking as bg;
        pub fn bad() {
            let _ = bg(|| 1);
        }
    "#;
    let p2 = check_rust_ast("core/src/live/bad.rs", aliased_spawn);
    assert!(p2.iter().any(|m| m.contains("supervise.rs") && m.contains("Fix:")), "{p2:?}");

    let aliased_http = r#"
        use reqwest::Client as Http;
        pub fn bad() {
            let _ = Http::builder();
        }
    "#;
    let p3 = check_rust_ast("core/src/out/bad.rs", aliased_http);
    assert!(p3.iter().any(|m| m.contains("http.rs") && m.contains("Fix:")), "{p3:?}");

    let sync_tauri_with_extra_attrs = r#"
        #[tauri::command]
        #[cfg(target_os = "macos")]
        pub fn sync_handler() -> u32 {
            42
        }
    "#;
    let p4 = check_rust_ast("app/src/cmd.rs", sync_tauri_with_extra_attrs);
    assert!(p4.iter().any(|m| m.contains("async fn") && m.contains("Fix:")), "{p4:?}");

    let upward_layer_and_dead_code = r#"
        use crate::{app, rt};
        #[allow(dead_code)]
        fn unused_helper() {
            let _ = super::super::other();
        }
    "#;
    let p5 = check_rust_ast("core/src/rt/bad.rs", upward_layer_and_dead_code);
    assert!(p5.iter().any(|m| m.contains("grouped `use crate::{...}`")), "{p5:?}");
    assert!(p5.iter().any(|m| m.contains("may not depend on `crate::app`")), "{p5:?}");
    assert!(p5.iter().any(|m| m.contains("super::super::")), "{p5:?}");
    assert!(p5.iter().any(|m| m.contains("#[allow(dead_code)]")), "{p5:?}");

    let multi_await_hub = r#"
        pub async fn run(rx: &mut Rx) {
            let _ = rx.recv().await;
            let _ = rx.recv().await;
        }
    "#;
    let p6 = check_rust_ast("core/src/app/hub.rs", multi_await_hub);
    assert!(p6.iter().any(|m| m.contains("`.await` expressions") && m.contains("Fix:")), "{p6:?}");

    let unguarded_macos_window_ops = r#"
        pub fn apply(win: &Win, top: bool) {
            let _ = win.set_always_on_top(top);
            let _ = win.set_visible_on_all_workspaces(top);
        }
    "#;
    let p7 = check_rust_ast("app/src/windows.rs", unguarded_macos_window_ops);
    assert_eq!(p7.len(), 2, "{p7:?}");
    assert!(p7.iter().all(|m| m.contains("collectionBehavior") && m.contains("Fix:")), "{p7:?}");

    let guarded_non_macos_window_ops = r#"
        pub fn apply(win: &Win, top: bool) {
            #[cfg(not(target_os = "macos"))]
            {
                let _ = win.set_always_on_top(top);
                let _ = win.set_visible_on_all_workspaces(top);
            }
        }
    "#;
    let p8 = check_rust_ast("app/src/windows.rs", guarded_non_macos_window_ops);
    assert!(p8.is_empty(), "{p8:?}");
}
