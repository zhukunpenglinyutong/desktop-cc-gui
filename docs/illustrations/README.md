# README 配图

中英文 README 使用 [assets/illustrations](../../assets/illustrations) 中的 WebP。每个场景各有中英文、深浅色四个版本。原始截图和排版中间文件放在已忽略的 `artifacts/readme/`。

## 重新生成

在仓库根目录执行。需要已安装项目依赖、本地的 `readme-illustrations` 技能及其 `scripts/` 依赖，以及 Chrome。当前裁剪坐标按 macOS 的字体度量校准。

1. 将 `SKILL` 指向本机技能目录，下载三枚插件的公开图标。截图过程中只允许访问本地预览服务。

   ```sh
   SKILL=/path/to/readme-illustrations
   mkdir -p artifacts/readme/icons
   for plugin in auto-title react-doctor token-meter; do
     curl -fsSL "https://raw.githubusercontent.com/zhukunpenglinyutong/ccgui-plugin-$plugin/main/docs/icon.png" \
       -o "artifacts/readme/icons/$plugin.png"
   done
   ```

2. 在另一个终端启动专用的前端预览服务，确认端口未被占用。无需启动桌面应用。

   ```sh
   pnpm exec vite --host 127.0.0.1 --port 51467 --strictPort
   ```

3. 在设置了 `SKILL` 的终端截图并渲染。

   ```sh
   node "$SKILL/scripts/capture.mjs" docs/illustrations/_scene.mjs --out artifacts/readme/shots
   node docs/illustrations/_pages.mjs "$SKILL"
   node "$SKILL/scripts/render.mjs" artifacts/readme --out assets/illustrations
   ```

4. 检查两种语言和主题的裁剪、断行和图标，再关闭预览服务。仅改文案或坐标时，重跑后两条命令即可。

`_preview.jsx` 用公开示例数据挂载实际的 React 组件，`_preview.html` 模拟桌面 IPC。示例会话、测试结果和 Git 差异仅供演示。插件条目取自[插件目录](https://github.com/zhukunpenglinyutong/ccgui-plugins)，介绍经过缩写和翻译。界面改版时，在 `_scene.mjs` 调整操作步骤，在 `_pages.mjs` 调整文案和裁剪范围。
