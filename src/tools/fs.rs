// Filesystem tools confined to the shared workspace (symlink-safe).

use super::{FnTool, ToolCtx, ToolOut, tool};
use crate::agent::perm;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

pub fn tools() -> Vec<FnTool> {
    vec![
        tool(
            "read_file",
            "Read a text file from the workspace. offset/limit are line numbers (1-based).",
            json!({"type":"object","properties":{"path":{"type":"string"},"offset":{"type":"integer"},"limit":{"type":"integer"}},"required":["path"]}),
            perm::FILE_READ,
            true,
            |c, a| Box::pin(read_file(c, a)),
        ),
        tool(
            "list_dir",
            "List a workspace directory (name, type, size).",
            json!({"type":"object","properties":{"path":{"type":"string"}}}),
            perm::FILE_READ,
            true,
            |c, a| Box::pin(list_dir(c, a)),
        ),
        tool(
            "write_file",
            "Create or overwrite (or append to) a workspace file; parent directories are created.",
            json!({"type":"object","properties":{"path":{"type":"string"},"content":{"type":"string"},"append":{"type":"boolean"}},"required":["path","content"]}),
            perm::FILE_WRITE,
            false,
            |c, a| Box::pin(write_file(c, a)),
        ),
        tool(
            "delete_file",
            "Delete a workspace file or empty directory.",
            json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
            perm::FILE_WRITE,
            false,
            |c, a| Box::pin(delete_file(c, a)),
        ),
    ]
}

/// Resolves `p` inside `root`, following symlinks of the existing prefix, and rejects escapes.
pub fn resolve(root: &Path, p: &str) -> Result<PathBuf, String> {
    let rel = Path::new(p.trim());
    let joined = if rel.is_absolute() {
        rel.to_path_buf()
    } else {
        root.join(rel)
    };
    let mut existing = joined.clone();
    let mut tail = vec![];
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return Err(format!("bad path {p}"));
        };
        tail.push(name.to_owned());
        if !existing.pop() {
            return Err(format!("bad path {p}"));
        }
    }
    let mut out = dunce::canonicalize(&existing).map_err(|e| format!("{p}: {e}"))?;
    for c in tail.into_iter().rev() {
        match Path::new(&c).components().next() {
            Some(Component::Normal(_)) => out.push(c),
            _ => return Err(format!("path {p} escapes the workspace")),
        }
    }
    if !out.starts_with(root) {
        return Err(format!("path {p} is outside the workspace"));
    }
    Ok(out)
}

async fn read_file(c: ToolCtx, a: Value) -> ToolOut {
    let path = match resolve(&c.rt.workspace, a["path"].as_str().unwrap_or("")) {
        Ok(p) => p,
        Err(e) => return ToolOut::err(e),
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let text = String::from_utf8_lossy(&bytes);
            let off = a["offset"].as_u64().unwrap_or(1).max(1) as usize - 1;
            let lim = a["limit"].as_u64().unwrap_or(2000) as usize;
            let lines: Vec<&str> = text.lines().skip(off).take(lim).collect();
            let total = text.lines().count();
            let mut s = lines.join("\n");
            if off + lines.len() < total {
                s.push_str(&format!(
                    "\n…[{} more lines; use offset]",
                    total - off - lines.len()
                ));
            }
            ToolOut::ok(s)
        }
        Err(e) => ToolOut::err(format!("{}: {e}", path.display())),
    }
}

async fn list_dir(c: ToolCtx, a: Value) -> ToolOut {
    let path = match resolve(&c.rt.workspace, a["path"].as_str().unwrap_or(".")) {
        Ok(p) => p,
        Err(e) => return ToolOut::err(e),
    };
    let mut rd = match tokio::fs::read_dir(&path).await {
        Ok(r) => r,
        Err(e) => return ToolOut::err(format!("{}: {e}", path.display())),
    };
    let mut items = vec![];
    while let Ok(Some(e)) = rd.next_entry().await {
        let md = e.metadata().await.ok();
        items.push(json!({"name": e.file_name().to_string_lossy(), "dir": md.as_ref().is_some_and(|m| m.is_dir()), "size": md.map(|m| m.len())}));
        if items.len() >= 500 {
            break;
        }
    }
    ToolOut::json(
        json!({"path": path.strip_prefix(&c.rt.workspace).unwrap_or(&path).display().to_string(), "items": items}),
    )
}

async fn write_file(c: ToolCtx, a: Value) -> ToolOut {
    let path = match resolve(&c.rt.workspace, a["path"].as_str().unwrap_or("")) {
        Ok(p) => p,
        Err(e) => return ToolOut::err(e),
    };
    let content = a["content"].as_str().unwrap_or("");
    if let Some(dir) = path.parent()
        && let Err(e) = tokio::fs::create_dir_all(dir).await
    {
        return ToolOut::err(e.to_string());
    }
    let r = if a["append"].as_bool() == Some(true) {
        use tokio::io::AsyncWriteExt;
        match tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .await
        {
            Ok(mut f) => f.write_all(content.as_bytes()).await,
            Err(e) => Err(e),
        }
    } else {
        tokio::fs::write(&path, content).await
    };
    match r {
        Ok(()) => ToolOut::ok(format!(
            "wrote {} bytes to {}",
            content.len(),
            path.strip_prefix(&c.rt.workspace)
                .unwrap_or(&path)
                .display()
        )),
        Err(e) => ToolOut::err(e.to_string()),
    }
}

async fn delete_file(c: ToolCtx, a: Value) -> ToolOut {
    let path = match resolve(&c.rt.workspace, a["path"].as_str().unwrap_or("")) {
        Ok(p) => p,
        Err(e) => return ToolOut::err(e),
    };
    if path == c.rt.workspace {
        return ToolOut::err("refusing to delete the workspace root".into());
    }
    let r = if path.is_dir() {
        tokio::fs::remove_dir(&path).await
    } else {
        tokio::fs::remove_file(&path).await
    };
    match r {
        Ok(()) => ToolOut::ok(format!("deleted {}", path.display())),
        Err(e) => ToolOut::err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve;

    #[test]
    fn resolve_blocks_escapes() {
        let tmp = std::env::temp_dir().join(format!("gondon-fs-{}", std::process::id()));
        let root = tmp.join("ws");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        let root = dunce::canonicalize(&root).unwrap();
        assert!(
            resolve(&root, "sub/new/file.txt")
                .unwrap()
                .starts_with(&root)
        );
        assert!(resolve(&root, "../outside.txt").is_err());
        assert!(resolve(&root, "sub/../../outside.txt").is_err());
        let outside = tmp.join("outside.txt");
        assert!(
            resolve(&root, outside.to_str().unwrap()).is_err(),
            "absolute path outside the workspace"
        );
        // Symlink creation needs admin rights on Windows; the check itself is platform-independent.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
            assert!(
                resolve(&root, "link/passwd").is_err(),
                "symlink out of the workspace must be rejected"
            );
        }
        assert!(
            resolve(&root, "nope/../../x").is_err(),
            "`..` in the non-existent tail must be rejected"
        );
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
