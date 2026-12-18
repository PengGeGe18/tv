# TV

## 更换图标
```
pnpm exec tauri icon ./icon.png
```

## 运行
```
npm run tauri dev
```

## 修改版本号
```
V=1.0.7 && sed -i '' -E "s/\"version\": \"[^\"]+\"/\"version\": \"$V\"/" package.json src-tauri/tauri.conf.json && sed -i '' -E "s/^version = \".*\"/version = \"$V\"/" src-tauri/Cargo.toml && (cd src-tauri && cargo build)
```