use super::*;

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn input_helpers_behave() {
        assert!(require_string(&json!("  "), "label", true).is_err());
        assert_eq!(require_string(&json!(" x "), "label", true).unwrap(), "x");
        assert_eq!(require_string(&json!(" x "), "label", false).unwrap(), " x ");
        assert!(require_string(&json!(5), "label", true).is_err());
        assert_eq!(optional_string(&Value::Null, "l").unwrap(), None);
        assert_eq!(optional_string(&json!("  "), "l").unwrap(), None);
        assert!(optional_string(&json!(3), "l").is_err());
        assert_eq!(clamp_int(&json!(5.9), 1, 10, 3), 5);
        assert_eq!(clamp_int(&json!("abc"), 1, 10, 3), 3);
        assert_eq!(clamp_int(&Value::Null, 1, 10, 3), 3);
        assert_eq!(clamp_int(&json!(99), 1, 10, 3), 10);
    }

    #[test]
    fn recent_objects_ttl_and_capacity() {
        let shared = ToolShared::new();
        for i in 0..(RECENT_MAX + 10) {
            shared.remember(&format!("f{i}"), "p", "n", false);
        }
        assert!(shared.recall("f0").is_none(), "最旧的应被淘汰");
        assert!(shared.recall(&format!("f{}", RECENT_MAX + 9)).is_some());
        // 记录的 parent/name 可回读
        shared.remember("recent-x", "parent-1", "n.txt", false);
        let rec = shared.recall("recent-x").unwrap();
        assert_eq!(rec.parent_fid, "parent-1");
        assert_eq!(rec.name, "n.txt");
    }

    #[test]
    fn read_text_at_handles_encoding_and_truncation() {
        let dir = std::env::temp_dir().join(format!("qk-rt-{}", &uuid::Uuid::new_v4().to_string()[..8]));
        std::fs::create_dir_all(&dir).unwrap();
        // 正常 UTF-8
        let p1 = dir.join("ok.txt");
        std::fs::write(&p1, "你好 world").unwrap();
        let r = read_text_at(&p1, 256 * 1024).unwrap();
        assert_eq!(r["text"], json!("你好 world"));
        assert_eq!(r["truncated"], json!(false));
        assert_eq!(r["encoding"], json!("utf-8"));
        // BOM 去除但 bytes 如实
        let p2 = dir.join("bom.txt");
        std::fs::write(&p2, "\u{feff}abc".as_bytes()).unwrap();
        let r2 = read_text_at(&p2, 1024).unwrap();
        assert_eq!(r2["text"], json!("abc"));
        // NUL → LIMIT（二进制不猜编码）
        let p3 = dir.join("bin.txt");
        std::fs::write(&p3, [0x61, 0x00, 0x62]).unwrap();
        assert_eq!(read_text_at(&p3, 1024).unwrap_err().code, AgentError::Limit);
        // 截断切在多字节中间 → 回退到字符边界
        let p4 = dir.join("cut.txt");
        std::fs::write(&p4, "你好你好".as_bytes()).unwrap();
        let r4 = read_text_at(&p4, 5).unwrap(); // "你"(3B)+"你"前2B → 回退到 3 字节
        assert_eq!(r4["truncated"], json!(true));
        assert_eq!(r4["text"], json!("你"));
        // 非 UTF-8（无效序列，非截断所致）→ LIMIT
        let p5 = dir.join("bad.txt");
        std::fs::write(&p5, [0xFF, 0xFE, 0xFD]).unwrap();
        assert_eq!(read_text_at(&p5, 1024).unwrap_err().code, AgentError::Limit);
        // 不存在的文件 → NOT_FOUND
        assert_eq!(
            read_text_at(&dir.join("nope.txt"), 100).unwrap_err().code,
            AgentError::NotFound
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scope_matches_delegates() {
        assert!(scope_matches("a", &[], &["a".into()]));
        assert!(!scope_matches("b", &["c".into()], &["a".into()]));
    }
}

#[cfg(test)]
mod fake_tests {
    use super::*;
    use crate::config::ScopeSnapshot;
    use crate::registry::ToolContext;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// 内存假网盘（只实现工具层用到的 fs/transfer 方法）。
    #[derive(Default)]
    struct FakeDrive {
        nodes: Mutex<HashMap<String, Value>>, // fid -> {fid,name,dir,size,pdirFid,updatedAt,category,ext}
        removed: Mutex<Vec<String>>,
        uploads: Mutex<Vec<Value>>,
        downloads: Mutex<Vec<Value>>,
        download_dir: Mutex<String>,
        transfers: Mutex<Vec<Value>>,
        fail_removed_lookup: std::sync::atomic::AtomicBool,
        transfer_list_error: Mutex<Option<(String, String)>>,
    }

    impl FakeDrive {
        fn with_root() -> Self {
            let d = FakeDrive::default();
            {
                let mut nodes = d.nodes.lock().unwrap();
                nodes.insert(
                    "root".into(),
                    json!({"fid":"root","name":"授权根","dir":true,"size":0,"pdirFid":"0","updatedAt":0,"category":0,"ext":""}),
                );
            }
            d
        }
        fn add(&self, fid: &str, name: &str, dir: bool, pdir: &str, size: i64) {
            self.nodes.lock().unwrap().insert(
                fid.into(),
                json!({"fid":fid,"name":name,"dir":dir,"size":size,"pdirFid":pdir,"updatedAt":1700000000000i64,"category":0,"ext": if dir {""} else {name.rsplit('.').next().unwrap_or("")}}),
            );
        }
        fn mkdir(&self, fid: &str, name: &str, parent: &str) {
            self.add(fid, name, true, parent, 0);
        }
        fn rename(&self, fid: &str, name: &str) {
            if let Some(n) = self.nodes.lock().unwrap().get_mut(fid) {
                n["name"] = json!(name);
            }
        }
        fn move_node(&self, fid: &str, parent: &str) {
            if let Some(n) = self.nodes.lock().unwrap().get_mut(fid) {
                n["pdirFid"] = json!(parent);
            }
        }
        fn remove_nodes(&self, fids: &[String]) {
            let mut nodes = self.nodes.lock().unwrap();
            let mut removed = self.removed.lock().unwrap();
            for f in fids {
                // 目录连同子项一起删除（与网盘语义一致）
                let mut to_remove = vec![f.clone()];
                loop {
                    let mut extra: Vec<String> = Vec::new();
                    for (k, v) in nodes.iter() {
                        if to_remove.contains(&v["pdirFid"].as_str().unwrap_or("").to_string()) {
                            extra.push(k.clone());
                        }
                    }
                    let before = to_remove.len();
                    for e in extra {
                        if !to_remove.contains(&e) {
                            to_remove.push(e);
                        }
                    }
                    if to_remove.len() == before {
                        break;
                    }
                }
                for k in to_remove {
                    nodes.remove(&k);
                    removed.push(k);
                }
            }
        }
    }

    impl HostDeps for FakeDrive {
        fn core_call<'a>(
            &'a self,
            _generation: u64,
            method: &'a str,
            params: &'a Value,
        ) -> DepsFuture<'a, Result<Value, AgentToolError>> {
            Box::pin(async move {
                let p = params.clone();
                match method {
                    "fs.info" => {
                        let fid = p["fid"].as_str().unwrap_or("");
                        match self.nodes.lock().unwrap().get(fid) {
                            Some(n) => Ok(n.clone()),
                            None if self.fail_removed_lookup.load(std::sync::atomic::Ordering::Relaxed) => Err(AgentToolError::from_upstream("NETWORK","暂时无法核对",None)),
                            None => Err(AgentToolError::from_upstream("NOT_FOUND", "未找到该文件", None)),
                        }
                    }
                    "fs.list" => {
                        let parent = p["pdirFid"].as_str().unwrap_or("");
                        let list: Vec<Value> = self
                            .nodes
                            .lock()
                            .unwrap()
                            .values()
                            .filter(|n| n["pdirFid"].as_str() == Some(parent))
                            .cloned()
                            .collect();
                        Ok(json!({"list": list, "total": list.len(), "page":1, "size":200, "hasMore": false}))
                    }
                    "fs.search" => {
                        let kw = p["keyword"].as_str().unwrap_or("").to_lowercase();
                        let list: Vec<Value> = self
                            .nodes
                            .lock()
                            .unwrap()
                            .values()
                            .filter(|n| n["name"].as_str().unwrap_or("").to_lowercase().contains(&kw))
                            .cloned()
                            .collect();
                        Ok(json!({"list": list, "total": list.len(), "page":1, "size":50, "hasMore": false}))
                    }
                    "fs.mkdir" => {
                        let name = p["name"].as_str().unwrap_or("");
                        let parent = p["pdirFid"].as_str().unwrap_or("0");
                        let fid = format!("dir-{name}");
                        self.mkdir(&fid, name, parent);
                        Ok(json!({"done": true}))
                    }
                    "fs.rename" => {
                        let fid = p["fid"].as_str().unwrap_or("");
                        let name = p["name"].as_str().unwrap_or("");
                        self.rename(fid, name);
                        Ok(json!({"done": true}))
                    }
                    "fs.move" => {
                        let to = p["toFid"].as_str().unwrap_or("");
                        if let Some(fids) = p["fids"].as_array() {
                            for f in fids {
                                self.move_node(f.as_str().unwrap_or(""), to);
                            }
                        }
                        Ok(json!({"done": false,"taskId":"async-move"}))
                    }
                    "fs.copy" => Ok(json!({"done": false,"taskId":"async-copy"})),
                    "fs.remove" => {
                        let fids: Vec<String> = p["fids"].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()).unwrap_or_default();
                        self.remove_nodes(&fids);
                        Ok(json!({"done": false,"taskId":"async-delete"}))
                    }
                    "fs.waitTask" => Ok(json!({"done": true})),
                    "auth.status" => Ok(json!({"loggedIn": true, "expired": false, "nickname": "测试", "memberLabel": ""})),
                    "auth.quota" => Ok(json!({"total": 100, "used": 10, "free": 90})),
                    _ => Err(AgentToolError::new(AgentError::InvalidArg, format!("fake 未实现 {method}"))),
                }
            })
        }

        fn transfer_call<'a>(
            &'a self,
            method: &'a str,
            params: &'a Value,
        ) -> DepsFuture<'a, Result<Value, AgentToolError>> {
            Box::pin(async move {
                match method {
                    "transfer.list" => {
                        if let Some((code, msg)) = self.transfer_list_error.lock().unwrap().clone() {
                            return Err(AgentToolError::from_upstream(&code, msg, None));
                        }
                        Ok(Value::Array(self.transfers.lock().unwrap().clone()))
                    }
                    "transfer.download" => {
                        self.downloads.lock().unwrap().push(params.clone());
                        Ok(json!(["task-dl-1"]))
                    }
                    "transfer.upload" => {
                        self.uploads.lock().unwrap().push(params.clone());
                        Ok(json!(["task-up-1"]))
                    }
                    "transfer.pause" | "transfer.resume" | "transfer.retry" | "transfer.cancel" => Ok(json!({"done": true})),
                    _ => Err(AgentToolError::new(AgentError::InvalidArg, format!("fake 未实现 {method}"))),
                }
            })
        }

        fn download_dir(&self) -> String {
            self.download_dir.lock().unwrap().clone()
        }
        fn session_generation(&self) -> u64 {
            1
        }
    }

    struct Harness {
        deps: std::sync::Arc<FakeDrive>,
        tools: std::sync::Arc<QuarkTools>,
        #[allow(dead_code)]
        dir: std::path::PathBuf,
    }

    fn harness(_scope: ScopeSnapshot) -> Harness {
        // 短路径：Unix socket 路径受 SUN_LEN 限制（macOS temp_dir 本身就很长）。
        let dir = std::path::PathBuf::from(format!(
            "/tmp/qk-tools-{}-{}",
            std::process::id(),
            &uuid::Uuid::new_v4().to_string()[..8]
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let deps = std::sync::Arc::new(FakeDrive::with_root());
        let journal = std::sync::Arc::new(crate::journal::Journal::open(&dir).unwrap());
        let plans = std::sync::Arc::new(crate::plans::PlanStore::new());
        let tools = std::sync::Arc::new(QuarkTools::new(deps.clone(), journal, plans));
        Harness { deps, tools, dir }
    }

    fn ctx_with(scope: ScopeSnapshot) -> ToolContext {
        ToolContext { actor: "agent".into(), generation: 1, scope }
    }

    fn scope(roots: &[&str], write: bool, local_write: &[&std::path::Path]) -> ScopeSnapshot {
        ScopeSnapshot {
            remote_roots: roots.iter().map(|s| s.to_string()).collect(),
            write_mode: if write { "scoped-write".into() } else { "read-only".into() },
            allow_delete: false,
            local_read_roots: vec![],
            local_write_roots: local_write.iter().map(|p| p.to_path_buf()).collect(),
        }
    }

    fn scope_deletable(roots: &[&str], local_write: &[&std::path::Path]) -> ScopeSnapshot {
        let mut s = scope(roots, true, local_write);
        s.allow_delete = true;
        s
    }

    async fn run(h: &Harness, ctx: &ToolContext, name: &str, args: Value) -> Value {
        h.tools.execute(ctx, name, &args).await.unwrap_or_else(|e| json!({"error": e.to_json()}))
    }

    #[tokio::test]
    async fn list_dir_requires_scope_and_enforces_page_cap() {
        // 无授权根 → OUT_OF_SCOPE
        let h = harness(scope(&[], true, &[]));
        let ctx = ctx_with(scope(&[], true, &[]));
        let out = run(&h, &ctx, "list_dir", json!({})).await;
        assert_eq!(out["error"]["code"], "AGENT_OUT_OF_SCOPE");
        // 有根 → 列出；size 超 200 被压并提示
        let h2 = harness(scope(&["root"], true, &[]));
        h2.deps.add("file-1", "a.txt", false, "root", 10);
        let ctx2 = ctx_with(scope(&["root"], true, &[]));
        let out2 = run(&h2, &ctx2, "list_dir", json!({"size": 500})).await;
        assert_eq!(out2["size"], 200);
        assert_eq!(out2["truncated"], true);
        assert!(out2["truncation_note"].as_str().unwrap().contains("超过单页上限"));
        assert_eq!(out2["list"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn write_tools_reject_in_read_only_mode() {
        let h = harness(scope(&["root"], false, &[]));
        let ctx = ctx_with(scope(&["root"], false, &[]));
        h.deps.add("f", "node.txt", false, "root", 1);
        h.deps.add("a", "aaa.txt", false, "root", 1);
        for (name, args) in [
            ("create_folder", json!({"name": "x"})),
            ("rename_entry", json!({"fid": "f", "name": "n"})),
            ("move_entries", json!({"fids": ["a"], "to_fid": "root"})),
            ("delete_entries", json!({"fids": ["a"], "dry_run": true})),
        ] {
            let out = run(&h, &ctx, name, args).await;
            assert_eq!(out["error"]["code"], "AGENT_READ_ONLY", "{name}");
        }
    }

    #[tokio::test]
    async fn all_write_tools_rejected_in_read_only_mode() {
        // qck 10.6.4：全部写入口逐一验证只读拦截（不止 4 个）。
        let tmp = std::env::temp_dir();
        let h = harness(scope(&["root"], false, &[&tmp]));
        h.deps.add("f", "node.txt", false, "root", 1);
        h.deps.add("a", "aaa.txt", false, "root", 1);
        h.deps.transfers.lock().unwrap().push(json!({"id":"t1","kind":"download","fid":"root","name":"a","size":1,"transferred":0,"status":"running","attempts":0,"createdAt":0,"updatedAt":0}));
        let src = tmp.join("qk-agent-ro-src.txt");
        std::fs::write(&src, b"x").unwrap();
        let ctx = ctx_with(scope(&["root"], false, &[&tmp]));
        for (name, args) in [
            ("create_folder", json!({"name": "x"})),
            ("rename_entry", json!({"fid": "f", "name": "n"})),
            ("move_entries", json!({"fids": ["a"], "to_fid": "root"})),
            ("copy_entries", json!({"fids": ["a"], "to_fid": "root"})),
            ("download_files", json!({"fids": ["a"]})),
            ("upload_file", json!({"local_path": src.to_string_lossy()})),
            ("save_text_file", json!({"name": "n.txt", "text": "t"})),
            ("transfer_control", json!({"task_id": "t1", "action": "pause"})),
            ("plan_execute", json!({"plan_id": "p", "revision": 1, "content_hash": "h"})),
            ("delete_entries", json!({"fids": ["a"], "dry_run": true})),
        ] {
            let out = run(&h, &ctx, name, args).await;
            assert_eq!(out["error"]["code"], "AGENT_READ_ONLY", "{name} 应被只读拦截: {out}");
        }
        // 假网盘确认没有任何写发生
        assert!(h.deps.uploads.lock().unwrap().is_empty());
        let _ = std::fs::remove_file(&src);
    }

    #[tokio::test]
    async fn delete_requires_dry_run_and_matching_confirm_names() {
        let h = harness(scope_deletable(&["root"], &[]));
        h.deps.add("f1", "报告.txt", false, "root", 3);
        h.deps.add("f2", "图片.jpg", false, "root", 3);
        // 默认 scoped-write 但 allow_delete=false 时，必须拒绝删除！
        let ro_del = run(&h, &ctx_with(scope(&["root"], true, &[])), "delete_entries", json!({"fids": ["f1"]})).await;
        assert_eq!(ro_del["error"]["code"], "AGENT_READ_ONLY");
        let ctx = ctx_with(scope_deletable(&["root"], &[]));
        // dry_run 默认 true → 只列目标，不删除
        let out = run(&h, &ctx, "delete_entries", json!({"fids": ["f1", "f2"]})).await;
        assert_eq!(out["dry_run"], true);
        assert_eq!(out["entries"].as_array().unwrap().len(), 2);
        assert!(h.deps.removed.lock().unwrap().is_empty());
        // 错误名称 → 拒绝
        let bad = run(&h, &ctx, "delete_entries", json!({"fids": ["f1","f2"], "dry_run": false, "confirm_names": ["报告.txt"]})).await;
        assert_eq!(bad["error"]["code"], "AGENT_CONFLICT");
        assert!(h.deps.removed.lock().unwrap().is_empty());
        // 正确名称 → 删除并逐项核对为 deleted
        let ok = run(&h, &ctx, "delete_entries", json!({"fids": ["f1","f2"], "dry_run": false, "confirm_names": ["图片.jpg","报告.txt"]})).await;
        assert_eq!(ok["deleted_to_recycle"], true);
        assert_eq!(ok["accepted"],true,"异步受理不等于 done=false 时未受理");
        let mut statuses: Vec<&str> = ok["results"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect();
        statuses.sort();
        assert_eq!(statuses, vec!["deleted", "deleted"]);
        let removed = h.deps.removed.lock().unwrap().clone();
        assert!(removed.contains(&"f1".to_string()) && removed.contains(&"f2".to_string()));
    }

    #[tokio::test]
    async fn approximate_recent_metadata_cannot_authorize_a_remote_object() {
        let h=harness(scope(&["root"],true,&[]));
        h.tools.shared.remember("gone","root","old.txt",false);
        let out=run(&h,&ctx_with(scope(&["root"],true,&[])),"file_info",json!({"fid":"gone"})).await;
        assert_eq!(out["error"]["code"],"AGENT_OUT_OF_SCOPE");
    }

    #[tokio::test]
    async fn rename_reads_fresh_metadata_and_async_moves_are_accepted_before_completion() {
        let h=harness(scope(&["root"],true,&[]));let ctx=ctx_with(scope(&["root"],true,&[]));
        h.deps.add("f1","old.txt",false,"root",3);h.deps.mkdir("dest","dest","root");
        let renamed=run(&h,&ctx,"rename_entry",json!({"fid":"f1","name":"new.txt"})).await;
        assert_eq!(renamed["verified"],true);assert_eq!(renamed["observed_after"],"new.txt");
        let moved=run(&h,&ctx,"move_entries",json!({"fids":["f1"],"to_fid":"dest"})).await;
        assert_eq!(moved["accepted"],true);assert_eq!(moved["completed"],false);
        assert_eq!(h.deps.nodes.lock().unwrap()["f1"]["pdirFid"],"dest");
        let copied=run(&h,&ctx,"copy_entries",json!({"fids":["f1"],"to_fid":"root"})).await;
        assert_eq!(copied["accepted"],true);assert_eq!(copied["completed"],false);
    }

    #[tokio::test]
    async fn accepted_delete_with_unavailable_verification_is_not_confirmed_deleted() {
        let h=harness(scope_deletable(&["root"],&[]));
        h.deps.add("f1","报告.txt",false,"root",3);
        h.deps.fail_removed_lookup.store(true,std::sync::atomic::Ordering::Relaxed);
        let out=run(&h,&ctx_with(scope_deletable(&["root"],&[])),"delete_entries",json!({"fids":["f1"],"dry_run":false,"confirm_names":["报告.txt"]})).await;
        assert_eq!(out["accepted"],true);
        assert_eq!(out["deleted_to_recycle"],false);
        assert_eq!(out["results"][0]["status"],"uncertain");
        assert_eq!(h.deps.removed.lock().unwrap().as_slice(),["f1"]);
    }

    #[tokio::test]
    async fn delete_out_of_scope_rejected_and_folder_deletes_children() {
        let h = harness(scope_deletable(&["root"], &[]));
        h.deps.add("outside", "x", false, "0", 1);
        h.deps.mkdir("folder-1", "待删目录", "root");
        h.deps.add("child-1", "child.txt", false, "folder-1", 1);
        let ctx = ctx_with(scope_deletable(&["root"], &[]));
        let bad = run(&h, &ctx, "delete_entries", json!({"fids": ["outside"], "dry_run": false, "confirm_names": ["x"]})).await;
        assert_eq!(bad["error"]["code"], "AGENT_OUT_OF_SCOPE");
        // 目录删除连带子项
        let ok = run(&h, &ctx, "delete_entries", json!({"fids": ["folder-1"], "dry_run": false, "confirm_names": ["待删目录"]})).await;
        assert_eq!(ok["results"][0]["status"], "deleted");
        let removed = h.deps.removed.lock().unwrap().clone();
        assert!(removed.contains(&"folder-1".to_string()));
        assert!(removed.contains(&"child-1".to_string()));
    }

    #[tokio::test]
    async fn move_into_itself_is_rejected() {
        let h = harness(scope(&["root"], true, &[]));
        h.deps.mkdir("dir-a", "A", "root");
        h.deps.mkdir("dir-a-child", "child", "dir-a");
        let ctx = ctx_with(scope(&["root"], true, &[]));
        let out = run(&h, &ctx, "move_entries", json!({"fids": ["dir-a"], "to_fid": "dir-a-child"})).await;
        assert_eq!(out["error"]["code"], "AGENT_INVALID_ARG");
        assert!(out["error"]["message"].as_str().unwrap().contains("子目录"));
        // 移动到自身
        let out2 = run(&h, &ctx, "move_entries", json!({"fids": ["dir-a"], "to_fid": "dir-a"})).await;
        assert_eq!(out2["error"]["code"], "AGENT_INVALID_ARG");
    }

    #[tokio::test]
    async fn transfer_control_rejects_unknown_action_and_requires_write() {
        let h = harness(scope(&["root"], true, &[]));
        h.deps.transfers.lock().unwrap().push(json!({"id":"t1","kind":"download","fid":"root","name":"a","size":1,"transferred":0,"status":"running","attempts":0,"createdAt":0,"updatedAt":0}));
        let ctx = ctx_with(scope(&["root"], true, &[]));
        let bad = run(&h, &ctx, "transfer_control", json!({"task_id":"t1","action":"clear"})).await;
        assert_eq!(bad["error"]["code"], "AGENT_INVALID_ARG");
        let ro_ctx = ctx_with(scope(&["root"], false, &[]));
        let ro = run(&h, &ro_ctx, "transfer_control", json!({"task_id":"t1","action":"pause"})).await;
        assert_eq!(ro["error"]["code"], "AGENT_READ_ONLY");
        let ok = run(&h, &ctx, "transfer_control", json!({"task_id":"t1","action":"pause"})).await;
        assert_eq!(ok["action"], "pause");
        assert_eq!(ok["status_before"], "running");
    }

    #[tokio::test]
    async fn tree_dir_respects_depth_and_entry_limits() {
        let h = harness(scope(&["root"], true, &[]));
        h.deps.add("f-at-root", "a.txt", false, "root", 1);
        h.deps.mkdir("d1", "D1", "root");
        h.deps.add("f-in-d1", "b.txt", false, "d1", 1);
        h.deps.mkdir("d2", "D2", "d1");
        h.deps.add("f-in-d2", "c.txt", false, "d2", 1);
        let ctx = ctx_with(scope(&["root"], true, &[]));
        // 深度 1：只能看到根下文件；子目录因深度上限 incomplete_subtrees+1
        let out = run(&h, &ctx, "tree_dir", json!({"root_fid": "root", "max_depth": 1, "max_entries": 100})).await;
        assert_eq!(out["count"], 1);
        assert_eq!(out["incomplete_subtrees"], 1);
        // 深度 2 + include_dirs：看到 D1 与其中文件；D2 计为未展开
        let out2 = run(&h, &ctx, "tree_dir", json!({"root_fid": "root", "max_depth": 2, "max_entries": 100, "include_dirs": true})).await;
        let rels: Vec<&str> = out2["entries"].as_array().unwrap().iter().map(|e| e["rel_path"].as_str().unwrap()).collect();
        assert!(rels.contains(&"D1"));
        assert!(rels.contains(&"D1/b.txt"));
        assert_eq!(out2["incomplete_subtrees"], 1);
        // 条目上限截断
        let out3 = run(&h, &ctx, "tree_dir", json!({"root_fid": "root", "max_depth": 8, "max_entries": 1})).await;
        assert_eq!(out3["truncated"], true);
    }

    #[tokio::test]
    async fn plan_create_execute_binds_to_content_hash() {
        let h = harness(scope(&["root"], true, &[]));
        h.deps.add("p1", "photo.jpg", false, "root", 3);
        h.deps.add("p2", "doc.pdf", false, "root", 3);
        let ctx = ctx_with(scope(&["root"], true, &[]));
        let out = run(&h, &ctx, "plan_create", json!({"root_fid": "root", "by": "ext"})).await;
        let plan = out["plan"].clone();
        let plan_id = plan["plan_id"].as_str().unwrap().to_string();
        let revision = plan["revision"].as_u64().unwrap();
        let hash = plan["content_hash"].as_str().unwrap().to_string();
        assert_eq!(plan["summary"]["total"], 2);
        // 缺哈希 → PLAN_STALE
        let exec1 = run(&h, &ctx, "plan_execute", json!({"plan_id": plan_id, "revision": revision})).await;
        assert_eq!(exec1["error"]["code"], "AGENT_PLAN_STALE");
        // 正确授权 → 执行成功（move 到「图片」「文档」目录）
        let exec2 = run(&h, &ctx, "plan_execute", json!({"plan_id": plan_id, "revision": revision, "content_hash": hash})).await;
        assert_eq!(exec2["summary"]["accepted"], 2);
        assert_eq!(exec2["partial"], false);
        // 重复执行 → CONFLICT
        let exec3 = run(&h, &ctx, "plan_execute", json!({"plan_id": plan_id, "revision": revision, "content_hash": plan["content_hash"]})).await;
        assert_eq!(exec3["error"]["code"], "AGENT_CONFLICT");
    }

    #[tokio::test]
    async fn upload_name_with_path_separator_rejected_and_staged_copy_used() {
        let tmp = std::env::temp_dir();
        let h = harness(scope(&["root"], true, &[&tmp]));
        let src = std::env::temp_dir().join("qk-agent-src.txt");
        std::fs::write(&src, b"hi").unwrap();
        let ctx = ctx_with(scope(&["root"], true, &[&tmp]));
        let bad = run(&h, &ctx, "upload_file", json!({"local_path": src.to_string_lossy(), "name": "../evil.txt"})).await;
        assert_eq!(bad["error"]["code"], "AGENT_INVALID_ARG");
        // 改名上传 → 使用 staged 副本，原文件不动
        let ok = run(&h, &ctx, "upload_file", json!({"local_path": src.to_string_lossy(), "name": "renamed.txt", "wait": false})).await;
        assert_eq!(ok["name"], "renamed.txt");
        let uploads = h.deps.uploads.lock().unwrap().clone();
        assert_eq!(uploads.len(), 1);
        let uploaded_path = uploads[0]["localPaths"][0].as_str().unwrap();
        assert!(uploaded_path.ends_with("renamed.txt"));
        let _ = std::fs::remove_file(&src);
    }

    #[tokio::test]
    async fn gateway_end_to_end_with_node_cli_adapter() {
        // 真实网关 + 真实工具层 + 假网盘 + 真实 Node CLI 适配器子进程（离线闭环）。
        use crate::gateway::{AccessSnapshot, AgentGateway, ConfigSource};
        let h = harness(scope(&["root"], true, &[]));
        h.deps.add("file-1", "a.txt", false, "root", 10);

        struct Source {
            token: String,
            scope: ScopeSnapshot,
        }
        impl ConfigSource for Source {
            fn access(&self) -> AccessSnapshot {
                AccessSnapshot { enabled: true, token: self.token.clone() }
            }
            fn scope(&self) -> ScopeSnapshot {
                self.scope.clone()
            }
        }
        let token = "a".repeat(64);
        let source = std::sync::Arc::new(Source {
            token: token.clone(),
            scope: scope(&["root"], true, &[]),
        });
        let registry: std::sync::Arc<dyn crate::registry::ToolRegistry> = h.tools.clone();
        let journal = std::sync::Arc::new(crate::journal::Journal::open(&h.dir).unwrap());
        let gateway = std::sync::Arc::new(AgentGateway::new(source, registry, journal));
        #[cfg(unix)] let sock = h.dir.join("bridge.sock");
        #[cfg(windows)] let sock=std::path::PathBuf::from(format!(r"\\.\pipe\qk-cli-test-{}",uuid::Uuid::new_v4()));
        gateway.clone().start(&sock.to_string_lossy()).await.unwrap();

        let script = std::env::var_os("QDL_REPO_ROOT")
            .map(|r| std::path::PathBuf::from(r).join("tools").join("agent-cli.js"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("{}/../../tools/agent-cli.js", env!("CARGO_MANIFEST_DIR")));
        let run_cli = |args: Vec<String>| {
            let sock = sock.to_string_lossy().to_string();
            let token = token.clone();
            let script = script.clone();
            async move {
                tokio::task::spawn_blocking(move || {
                    std::process::Command::new("node")
                        .arg(&script)
                        .args(&args)
                        .env("QCK_AGENT_ENDPOINT", &sock)
                        .env("QCK_AGENT_TOKEN", &token)
                        .output()
                })
                .await
                .unwrap()
            }
        };

        // 1) status：真实 CLI 能认证并读到网关状态
        let out = run_cli(vec!["status".into()]).await.unwrap();
        assert!(out.status.success(), "stderr={}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(stdout.contains("\"toolCount\": 20"), "output={stdout}");

        // 2) tools：20 个工具定义（含新增 delete_entries）
        let out2 = run_cli(vec!["tools".into()]).await.unwrap();
        assert!(out2.status.success());
        let stdout2 = String::from_utf8_lossy(&out2.stdout);
        assert!(stdout2.contains("delete_entries"));

        // 3) call list_dir：真实工具执行走假网盘
        let out3 = run_cli(vec![
            "call".into(),
            "list_dir".into(),
            r#"{"pdir_fid":"root","size":5}"#.into(),
        ])
        .await
        .unwrap();
        assert!(out3.status.success(), "stderr={}", String::from_utf8_lossy(&out3.stderr));
        let stdout3 = String::from_utf8_lossy(&out3.stdout);
        assert!(stdout3.contains("a.txt"), "output={stdout3}");

        // 4) 错误 token 必须被拒
        let bad = tokio::task::spawn_blocking({
            let sock = sock.to_string_lossy().to_string();
            let script = script.clone();
            move || {
                std::process::Command::new("node")
                    .arg(&script)
                    .arg("status")
                    .env("QCK_AGENT_ENDPOINT", &sock)
                    .env("QCK_AGENT_TOKEN", "b".repeat(64))
                    .output()
            }
        })
        .await
        .unwrap()
        .unwrap();
        assert!(!bad.status.success());
        gateway.stop().await;
    }

    #[tokio::test]
    async fn drive_status_contains_no_credentials() {
        let h = harness(scope(&["root"], true, &[]));
        h.deps.transfers.lock().unwrap().push(json!({"id":"t1","kind":"upload","name":"a","size":1,"transferred":0,"status":"done","attempts":0,"createdAt":0,"updatedAt":0}));
        let ctx = ctx_with(scope(&["root"], true, &[]));
        let out = run(&h, &ctx, "drive_status", json!({})).await;
        let text = out.to_string().to_lowercase();
        for bad in ["token", "cookie", "authorization", "secret", "password", "session"] {
            assert!(!text.contains(bad), "drive_status 不应包含 {bad}");
        }
        assert_eq!(out["logged_in"], true);
        assert_eq!(out["quota_bytes"]["total"], 100);
        assert_eq!(out["agent"]["write_mode"], "scoped-write");
        assert_eq!(out["agent"]["allow_delete"], false);
    }

    #[tokio::test]
    async fn read_text_file_blocks_traversal_enforces_read_only_and_uses_verified_local_path() {
        let base = tempfile::tempdir().unwrap();
        let work = base.path().join("work");
        let outside = base.path().join("secret.txt");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(&outside, "HOST_SECRET_FILE").unwrap();

        let h = harness(scope(&["root"], false, &[&work]));
        // 恶意云端文件名试图通过 ../ 穿越到工作目录之外读取宿主敏感文件
        h.deps.add("evil-fid", "../secret.txt", false, "root", 16);

        // 1) 只读模式：绝不能读取 ../secret.txt，也不能触发 transfer.download 绕过只读模式！
        let ro_ctx = ctx_with(scope(&["root"], false, &[&work]));
        let ro_out = run(&h, &ro_ctx, "read_text_file", json!({"fid": "evil-fid"})).await;
        assert_eq!(
            ro_out["error"]["code"], "AGENT_READ_ONLY",
            "只读模式下下载触发必须被拦截: {ro_out}"
        );
        assert!(h.deps.downloads.lock().unwrap().is_empty());

        // 2) 可写模式：download_if_missing=false 绝不能因为 work.join("../secret.txt") 存在就读出宿主文件！
        let rw_ctx = ctx_with(scope(&["root"], true, &[&work]));
        let no_dl = run(
            &h,
            &rw_ctx,
            "read_text_file",
            json!({"fid": "evil-fid", "download_if_missing": false}),
        )
        .await;
        assert_eq!(no_dl["error"]["code"], "AGENT_NOT_FOUND");

        // 3) 若传输返回越界的 localPath，assert_local_path 必须拒绝（AGENT_OUT_OF_SCOPE）
        h.deps.transfers.lock().unwrap().push(json!({
            "id": "task-dl-1",
            "kind": "download",
            "fid": "evil-fid",
            "status": "done",
            "localPath": outside.to_string_lossy(),
        }));
        let escaped = run(&h, &rw_ctx, "read_text_file", json!({"fid": "evil-fid"})).await;
        assert_eq!(escaped["error"]["code"], "AGENT_OUT_OF_SCOPE");
        assert!(!escaped.to_string().contains("HOST_SECRET_FILE"));

        // 4) 传输把文件保存到去重后的实际路径（report (1).txt），read_text_file 必须按实际 localPath 读取
        let actual_file = work.join("report (1).txt");
        std::fs::write(&actual_file, "hello from dedup download").unwrap();
        h.deps.add("good-fid", "report.txt", false, "root", 25);
        h.deps.transfers.lock().unwrap().clear();
        h.deps.transfers.lock().unwrap().push(json!({
            "id": "task-dl-1",
            "kind": "download",
            "fid": "good-fid",
            "status": "done",
            "localPath": actual_file.to_string_lossy(),
        }));
        let ok = run(&h, &rw_ctx, "read_text_file", json!({"fid": "good-fid"})).await;
        assert_eq!(ok["text"], "hello from dedup download");
        assert_eq!(ok["name"], "report.txt");
    }

    #[tokio::test]
    async fn wait_for_transfers_aborts_immediately_on_error_without_deadlock() {
        let h = harness(scope(&["root"], true, &[]));
        *h.deps.transfer_list_error.lock().unwrap() =
            Some(("ABORTED".into(), "账号已切换，会话失效".into()));
        let env = h.tools.env(&ctx_with(scope(&["root"], true, &[])));
        let started = std::time::Instant::now();
        // 给 30 秒超时：若死循环会卡满 30 秒，修复后应立即退出（放宽到 5 秒避免低速机器误报）。
        let waited = env.wait_for_transfers(&["t-1".into()], 30_000).await;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "出错时必须立即退出，不能等待超时: {:?}",
            started.elapsed()
        );
        assert_eq!(waited["done"], false);
        assert_eq!(waited["aborted"], true);
        assert_eq!(waited["error"]["code"], "ABORTED");
    }

    #[test]
    fn serialize_task_reads_camel_case_and_snake_case_and_is_not_found_rejects_invalid_arg() {
        let camel = ToolEnv::serialize_task(&json!({
            "id": "t1",
            "kind": "upload",
            "name": "a.txt",
            "status": "error",
            "errorCode": "CONFLICT",
            "createdAt": 1001,
            "updatedAt": 1002,
            "pdirFid": "dir-9"
        }));
        assert_eq!(camel["errorCode"], "CONFLICT");
        assert_eq!(camel["createdAt"], 1001);
        assert_eq!(camel["updatedAt"], 1002);
        assert_eq!(camel["pdirFid"], "dir-9");

        let snake = ToolEnv::serialize_task(&json!({
            "id": "t2",
            "error_code": "NETWORK",
            "created_at": 2001,
            "updated_at": 2002,
            "pdir_fid": "dir-8"
        }));
        assert_eq!(snake["errorCode"], "NETWORK");
        assert_eq!(snake["createdAt"], 2001);
        assert_eq!(snake["updatedAt"], 2002);
        assert_eq!(snake["pdirFid"], "dir-8");

        // is_not_found：绝不能把 400 / INVALID_ARG 当成已删除！
        let invalid_local = AgentToolError::new(AgentError::InvalidArg, "参数无效");
        assert!(!is_not_found(&invalid_local));
        let invalid_up = AgentToolError::from_upstream("INVALID_ARG", "Bad Parameter", None);
        assert!(!is_not_found(&invalid_up));
        let not_found = AgentToolError::from_upstream("NOT_FOUND", "不存在", None);
        assert!(is_not_found(&not_found));
    }

    #[tokio::test]
    async fn search_files_requires_remote_roots_and_defaults_to_only_in_scope() {
        let h = harness(scope(&[], false, &[]));
        // 无授权目录 → 拒绝
        let denied = run(&h, &ctx_with(scope(&[], false, &[])), "search_files", json!({"keyword": "doc"})).await;
        assert_eq!(denied["error"]["code"], "AGENT_OUT_OF_SCOPE");

        // 有授权目录：默认 only_in_scope=true，不泄漏未授权目录的同名文件
        h.deps.add("in-1", "doc-inside.txt", false, "root", 10);
        h.deps.add("out-1", "doc-private.txt", false, "0", 10);
        let ok = run(
            &h,
            &ctx_with(scope(&["root"], false, &[])),
            "search_files",
            json!({"keyword": "doc"}),
        )
        .await;
        assert_eq!(ok["scope_filtered"], true);
        let fids: Vec<&str> = ok["list"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x["fid"].as_str())
            .collect();
        assert_eq!(fids, vec!["in-1"]);
    }

    #[tokio::test]
    async fn gateway_and_tools_write_single_redacted_journal_entry_without_body_leak() {
        use crate::gateway::{AccessSnapshot, AgentGateway, ConfigSource};
        let work = tempfile::tempdir().unwrap();
        let h = harness(scope(&["root"], true, &[work.path()]));
        let work_path = work.path().to_path_buf();
        struct Src(PathBuf);
        impl ConfigSource for Src {
            fn access(&self) -> AccessSnapshot {
                AccessSnapshot { enabled: true, token: "a".repeat(64) }
            }
            fn scope(&self) -> ScopeSnapshot {
                ScopeSnapshot {
                    remote_roots: vec!["root".into()],
                    write_mode: "scoped-write".into(),
                    allow_delete: false,
                    local_read_roots: vec![],
                    local_write_roots: vec![self.0.clone()],
                }
            }
        }
        let gateway = AgentGateway::new(
            std::sync::Arc::new(Src(work_path)),
            h.tools.clone() as std::sync::Arc<dyn crate::registry::ToolRegistry>,
            h.tools.journal.clone(),
        );
        let secret_body = "ULTRA_SECRET_NOTE_CONTENT_XYZ";
        gateway
            .call_tool(
                "save_text_file",
                &json!({"pdir_fid": "root", "name": "note.txt", "text": secret_body, "wait": false}),
                "mcp",
            )
            .await
            .unwrap();
        let records = h.tools.journal.list(20, None);
        assert_eq!(records.len(), 1, "不得重复写两条审计记录: {records:?}");
        let dumped = serde_json::to_string(&records).unwrap();
        assert!(!dumped.contains(secret_body), "审计日志绝不能包含正文内容: {dumped}");
        assert_eq!(records[0]["detail"]["args"]["text_bytes"], json!(secret_body.len()));
    }

    #[tokio::test]
    async fn s01_list_transfers_and_control_fail_closed_on_missing_refs() {
        let work = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let h = harness(scope(&["root"], true, &[work.path()]));
        let ctx = ctx_with(scope(&["root"], true, &[work.path()]));
        h.deps.transfers.lock().unwrap().extend([
            json!({"id":"no-ref","kind":"download","name":"share.bin","status":"done"}),
            json!({"id":"out-local","kind":"download","name":"x.bin","status":"done","localPath": outside.path().join("x.bin").to_string_lossy()}),
            json!({"id":"in-local","kind":"download","name":"ok.bin","status":"done","localPath": work.path().join("ok.bin").to_string_lossy()}),
        ]);
        let listed = run(&h, &ctx, "list_transfers", json!({})).await;
        let ids: Vec<&str> = listed["tasks"].as_array().unwrap().iter().filter_map(|t| t["id"].as_str()).collect();
        assert_eq!(ids, vec!["in-local"]);

        let denied = run(&h, &ctx, "transfer_control", json!({"task_id": "no-ref", "action": "pause"})).await;
        assert_eq!(denied["error"]["code"], "AGENT_OUT_OF_SCOPE");
    }

    #[tokio::test]
    async fn g20_transfer_control_and_list_enforce_both_remote_and_local_scope() {
        let rw_dir = tempfile::tempdir().unwrap();
        let ro_dir = tempfile::tempdir().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        let mut sc = scope(&["root"], true, &[rw_dir.path()]);
        sc.local_read_roots.push(ro_dir.path().to_path_buf());
        let h = harness(sc.clone());
        let ctx = ctx_with(sc);

        h.deps.transfers.lock().unwrap().extend([
            json!({
                "id": "dl-out", "kind": "download", "fid": "root", "name": "a.bin",
                "status": "paused", "localPath": outside_dir.path().join("a.bin").to_string_lossy()
            }),
            json!({
                "id": "dl-ro", "kind": "download", "fid": "root", "name": "b.bin",
                "status": "paused", "localPath": ro_dir.path().join("b.bin").to_string_lossy()
            }),
            json!({
                "id": "dl-rw", "kind": "download", "fid": "root", "name": "c.bin",
                "status": "paused", "localPath": rw_dir.path().join("c.bin").to_string_lossy()
            }),
            json!({
                "id": "ul-out", "kind": "upload", "pdirFid": "root", "name": "d.bin",
                "status": "paused", "localPath": outside_dir.path().join("d.bin").to_string_lossy()
            }),
            json!({
                "id": "ul-ro", "kind": "upload", "pdirFid": "root", "name": "e.bin",
                "status": "paused", "localPath": ro_dir.path().join("e.bin").to_string_lossy()
            }),
        ]);

        // list_transfers must exclude tasks whose localPath is outside local_roots even when remote fid is in scope
        let listed = run(&h, &ctx, "list_transfers", json!({})).await;
        let listed_ids: Vec<&str> = listed["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        assert_eq!(listed_ids, vec!["dl-ro", "dl-rw", "ul-ro"]);

        // transfer_control rejects out-of-scope localPath on both download & upload despite valid remote ref
        let dl_out = run(&h, &ctx, "transfer_control", json!({"task_id": "dl-out", "action": "resume"})).await;
        assert_eq!(dl_out["error"]["code"], "AGENT_OUT_OF_SCOPE");
        let ul_out = run(&h, &ctx, "transfer_control", json!({"task_id": "ul-out", "action": "resume"})).await;
        assert_eq!(ul_out["error"]["code"], "AGENT_OUT_OF_SCOPE");

        // Download into read-only local root requires write permission -> AGENT_READ_ONLY
        let dl_ro = run(&h, &ctx, "transfer_control", json!({"task_id": "dl-ro", "action": "resume"})).await;
        assert_eq!(dl_ro["error"]["code"], "AGENT_READ_ONLY");

        // Download into rw local root & upload from ro local root succeed
        let dl_rw = run(&h, &ctx, "transfer_control", json!({"task_id": "dl-rw", "action": "resume"})).await;
        assert_eq!(dl_rw["action"], "resume");
        let ul_ro = run(&h, &ctx, "transfer_control", json!({"task_id": "ul-ro", "action": "resume"})).await;
        assert_eq!(ul_ro["action"], "resume");
    }

    #[tokio::test]
    async fn d13_download_files_preserves_size_known_for_zero_byte_files() {
        let work = tempfile::tempdir().unwrap();
        let h = harness(scope(&["root"], true, &[work.path()]));
        let ctx = ctx_with(scope(&["root"], true, &[work.path()]));
        h.deps.nodes.lock().unwrap().insert(
            "zero-known".into(),
            json!({"fid": "zero-known", "name": "empty.txt", "dir": false, "size": 0, "sizeKnown": true, "pdirFid": "root", "updatedAt": 1, "category": 0, "ext": "txt"}),
        );
        h.deps.nodes.lock().unwrap().insert(
            "size-unknown".into(),
            json!({"fid": "size-unknown", "name": "mystery.bin", "dir": false, "size": 0, "sizeKnown": false, "pdirFid": "root", "updatedAt": 1, "category": 0, "ext": "bin"}),
        );
        let out = run(&h, &ctx, "download_files", json!({"fids": ["zero-known", "size-unknown"]})).await;
        assert_eq!(out["fids"], json!(["zero-known", "size-unknown"]));
        let downloads = h.deps.downloads.lock().unwrap();
        let dl_call = downloads.last().expect("transfer.download call");
        assert_eq!(dl_call["sizes"], json!([0, null]));
        assert_eq!(dl_call["sizeKnowns"], json!([true, false]));
    }

    #[tokio::test]
    async fn a01_a03_a09_a14_s04_s05_core_agent_tool_fixes() {
        let work = tempfile::tempdir().unwrap();
        let h = harness(scope(&["root"], true, &[work.path()]));
        let ctx = ctx_with(scope(&["root"], true, &[work.path()]));

        // A14 offset reading with multibyte UTF-8 boundary
        let large_p = work.path().join("utf8.txt");
        std::fs::write(&large_p, "你好世界ABC".as_bytes()).unwrap();
        let r1 = run(&h, &ctx, "read_text_file", json!({"path": large_p.to_string_lossy(), "offset": 0, "max_bytes": 6})).await;
        assert_eq!(r1["text"], "你好");
        assert_eq!(r1["has_more"], true);
        let r2 = run(&h, &ctx, "read_text_file", json!({"path": large_p.to_string_lossy(), "offset": 7, "max_bytes": 100})).await;
        assert_eq!(r2["text"], "界ABC");
        assert_eq!(r2["sha256_of"], "read_slice");

        // A09 stale cached download rejected when download_if_missing=false
        let cached = work.path().join("cloud.txt");
        std::fs::write(&cached, b"local-modified").unwrap();
        h.deps.add("f-cloud", "cloud.txt", false, "root", 5);
        h.deps.transfers.lock().unwrap().push(json!({
            "id": "dl-stale", "kind": "download", "fid": "f-cloud", "status": "done",
            "localPath": cached.to_string_lossy(), "updatedAt": 1000
        }));
        let stale = run(&h, &ctx, "read_text_file", json!({"fid": "f-cloud", "download_if_missing": false})).await;
        assert_eq!(stale["error"]["code"], "AGENT_CONFLICT");

        // S04 move filters already_in_target and verifies target is dir
        h.deps.add("f-in-root", "inroot.txt", false, "root", 1);
        h.deps.mkdir("dir-target", "目标", "root");
        let not_dir = run(&h, &ctx, "move_entries", json!({"fids": ["f-in-root"], "to_fid": "f-cloud"})).await;
        assert_eq!(not_dir["error"]["code"], "AGENT_INVALID_ARG");

        // S05 custom ext_groups priority + plan parent drift A01
        h.deps.add("pdf-1", "report.pdf", false, "root", 10);
        let created = run(&h, &ctx, "plan_create", json!({
            "root_fid": "root",
            "by": "ext",
            "ext_groups": {"资料": ["pdf"]}
        })).await;
        let pdf_entry = created["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["fid"] == "pdf-1")
            .unwrap();
        assert_eq!(pdf_entry["to_dir"], "资料");
        // Move pdf-1 to dir-target before plan_execute -> A01 marks unknown
        h.deps.nodes.lock().unwrap().get_mut("pdf-1").unwrap()["pdirFid"] = json!("dir-target");
        let exec = run(&h, &ctx, "plan_execute", json!({
            "plan_id": created["plan"]["plan_id"],
            "revision": created["plan"]["revision"],
            "content_hash": created["plan"]["content_hash"],
        })).await;
        let pdf_res = exec["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["fid"] == "pdf-1")
            .unwrap();
        assert_eq!(pdf_res["status"], "unknown");
        assert_eq!(exec["partial"], true);
    }

    #[tokio::test]
    async fn aud11_forbids_mutating_remote_root_and_probing_unauthorized_parent() {
        let h = harness(scope_deletable(&["work"], &[]));
        h.deps.mkdir("work", "工作目录", "0");
        h.deps.add("secret-sibling", "机密.txt", false, "0", 10);
        h.deps.mkdir("dest", "目标", "work");

        // 只读模式下 rename_entry(dry_run:true) 也绝不可探测未授权父目录 "0" 下的兄弟项
        let ro_ctx = ctx_with(scope(&["work"], false, &[]));
        let probe = run(
            &h,
            &ro_ctx,
            "rename_entry",
            json!({"fid": "work", "name": "机密.txt", "dry_run": true}),
        )
        .await;
        assert_eq!(probe["error"]["code"], "AGENT_OUT_OF_SCOPE");

        // 可写/可删模式下同样禁止重命名、移动、复制、删除授权根目录本身
        let rw_del_ctx = ctx_with(scope_deletable(&["work"], &[]));
        let ren = run(&h, &rw_del_ctx, "rename_entry", json!({"fid": "work", "name": "改名"})).await;
        assert_eq!(ren["error"]["code"], "AGENT_OUT_OF_SCOPE");

        let mv = run(
            &h,
            &rw_del_ctx,
            "move_entries",
            json!({"fids": ["work"], "to_fid": "dest"}),
        )
        .await;
        assert_eq!(mv["error"]["code"], "AGENT_OUT_OF_SCOPE");

        let cp = run(
            &h,
            &rw_del_ctx,
            "copy_entries",
            json!({"fids": ["work"], "to_fid": "dest"}),
        )
        .await;
        assert_eq!(cp["error"]["code"], "AGENT_OUT_OF_SCOPE");

        let del = run(
            &h,
            &rw_del_ctx,
            "delete_entries",
            json!({"fids": ["work"], "dry_run": true}),
        )
        .await;
        assert_eq!(del["error"]["code"], "AGENT_OUT_OF_SCOPE");
    }

    #[tokio::test]
    async fn aud12_filters_foreign_account_transfers_and_isolates_journal() {
        let work = tempfile::tempdir().unwrap();
        let h = harness(scope(&["root"], true, &[work.path()]));
        let ctx = ctx_with(scope(&["root"], true, &[work.path()]));
        h.deps.add("f-shared", "memo.txt", false, "root", 5);
        let cached = work.path().join("memo.txt");
        std::fs::write(&cached, b"hello").unwrap();

        h.deps.transfers.lock().unwrap().extend([
            json!({
                "id": "foreign-dl",
                "kind": "download",
                "fid": "f-shared",
                "name": "memo.txt",
                "status": "done",
                "accountMatch": false,
                "localPath": cached.to_string_lossy(),
                "updatedAt": 1700000000000i64
            }),
            json!({
                "id": "own-dl",
                "kind": "download",
                "fid": "f-shared",
                "name": "memo.txt",
                "status": "paused",
                "accountMatch": true,
                "localPath": cached.to_string_lossy(),
                "updatedAt": 1700000000000i64
            }),
        ]);

        // list_transfers 必须过滤 accountMatch: false
        let listed = run(&h, &ctx, "list_transfers", json!({})).await;
        let ids: Vec<&str> = listed["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        assert_eq!(ids, vec!["own-dl"]);

        // read_text_file 不得复用 accountMatch: false 的已下载缓存
        let read_out = run(
            &h,
            &ctx,
            "read_text_file",
            json!({"fid": "f-shared", "download_if_missing": false}),
        )
        .await;
        assert_eq!(read_out["error"]["code"], "AGENT_NOT_FOUND");

        // transfer_control 必须拒绝 accountMatch: false
        let ctrl = run(
            &h,
            &ctx,
            "transfer_control",
            json!({"task_id": "foreign-dl", "action": "pause"}),
        )
        .await;
        assert_eq!(ctrl["error"]["code"], "AGENT_OUT_OF_SCOPE");

        // list_journal 在换号边界后不再返回上一账号记录
        h.tools.journal.append(
            "tool",
            "search_files",
            "agent",
            "ok",
            &json!({"keyword": "account-a-only"}),
            &Value::Null,
        );
        let before = run(&h, &ctx, "list_journal", json!({"limit": 10})).await;
        assert_eq!(before["records"].as_array().unwrap().len(), 1);
        h.tools.journal.reset_for_account_change();
        let after = run(&h, &ctx, "list_journal", json!({"limit": 10})).await;
        assert!(after["records"].as_array().unwrap().is_empty());
    }

    #[tokio::test]
    async fn aud13_get_plan_rechecks_scope_and_catches_approximate_and_intra_batch_collisions() {
        let h = harness(scope(&["root"], true, &[]));
        let ctx = ctx_with(scope(&["root"], true, &[]));
        h.deps.mkdir("sub1", "子目录1", "root");
        h.deps.mkdir("sub2", "子目录2", "root");
        h.deps.mkdir("dest", "目标", "root");
        h.deps.add("dup1", "same.txt", false, "sub1", 4);
        h.deps.add("dup2", "same.txt", false, "sub2", 4);

        // 1) prepare_move_copy 捕获同批同名碰撞
        let mv_dup = run(
            &h,
            &ctx,
            "move_entries",
            json!({"fids": ["dup1", "dup2"], "to_fid": "dest", "allow_conflict": false}),
        )
        .await;
        assert_eq!(mv_dup["executed"], false);
        assert_eq!(mv_dup["conflicts"].as_array().unwrap().len(), 1);

        // 2) plan_create 捕获同批同名碰撞（至少一条标 conflict=true）
        let created = run(
            &h,
            &ctx,
            "plan_create",
            json!({"root_fid": "root", "by": "ext", "include_subdirs": true}),
        )
        .await;
        let plan_id = created["plan"]["plan_id"].as_str().unwrap().to_string();
        let plan_entries = created["entries"].as_array().unwrap();
        let conflict_count = plan_entries
            .iter()
            .filter(|e| e["conflict"].as_bool() == Some(true))
            .count();
        assert_eq!(conflict_count, 1, "同批两个 same.txt 应有且仅有一条标为冲突");

        // 3) get_plan 在撤销目录授权后拒绝读取
        let revoked_ctx = ctx_with(scope(&["other-root"], true, &[]));
        let denied_plan = run(&h, &revoked_ctx, "get_plan", json!({"plan_id": plan_id})).await;
        assert_eq!(denied_plan["error"]["code"], "AGENT_OUT_OF_SCOPE");

        // 4) plan_execute 拒绝 _approximate: true 的缓存条目（fail-closed 为 unknown）
        let h2 = harness(scope(&["root"], true, &[]));
        h2.deps.mkdir("dir-doc", "文档", "root");
        h2.deps.add("approx-1", "a.txt", false, "root", 4);
        let p2 = run(
            &h2,
            &ctx,
            "plan_create",
            json!({"root_fid": "root", "by": "ext"}),
        )
        .await;
        // 删除远端节点，仅保留本地 recent 近似缓存，迫使 safe_info 返回 _approximate=true
        h2.deps.nodes.lock().unwrap().remove("approx-1");
        h2.tools.shared.remember("approx-1", "root", "a.txt", false);
        let exec2 = run(
            &h2,
            &ctx,
            "plan_execute",
            json!({
                "plan_id": p2["plan"]["plan_id"],
                "revision": p2["plan"]["revision"],
                "content_hash": p2["plan"]["content_hash"],
            }),
        )
        .await;
        let row = exec2["results"].as_array().unwrap().first().unwrap();
        assert_eq!(row["status"], "unknown");
        assert_eq!(exec2["partial"], true);

        // 5) plan_execute 在手工构造的无 conflict 计划中仍拦截同批同名移动
        let p3 = h
            .tools
            .plans
            .create(
                "organize",
                "root",
                &json!({"by": "ext", "target_parent_fid": "root"}),
                &[
                    json!({"fid": "dup1", "name": "same.txt", "fromFid": "sub1", "toFid": "dest", "action": "move", "conflict": false}),
                    json!({"fid": "dup2", "name": "same.txt", "fromFid": "sub2", "toFid": "dest", "action": "move", "conflict": false}),
                ],
                "",
            )
            .unwrap();
        let exec3 = run(
            &h,
            &ctx,
            "plan_execute",
            json!({
                "plan_id": p3["plan_id"],
                "revision": p3["revision"],
                "content_hash": p3["content_hash"],
                "allow_conflict": false,
            }),
        )
        .await;
        let res3 = exec3["results"].as_array().unwrap();
        assert_eq!(res3[0]["status"], "accepted");
        assert_eq!(res3[1]["status"], "skipped");
    }
}
