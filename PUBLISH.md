# 发布

```sh
pnpm version:set 0.3.36
pnpm version:check
git add package.json src-tauri/tauri.conf.json src-tauri/Cargo.toml src-tauri/Cargo.lock PUBLISH.md
git commit -m "chore(release): 发布 0.3.36"
git tag v0.3.36
```
