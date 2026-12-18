#!/usr/bin/env node
// 在 `tauri android init` 之后补齐 Android 工程的构建准备：
// 1. 补权限声明与明文 HTTP 开关（模板只声明了 INTERNET，且 release 默认禁止明文）；
// 2. 注入 release 签名配置（Tauri 2 不读签名环境变量，只认 keystore.properties + Gradle signingConfigs）。
import { cpSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';

const androidDir = resolve('src-tauri/gen/android');
const manifestPath = join(androidDir, 'app/src/main/AndroidManifest.xml');
const gradlePath = join(androidDir, 'app/build.gradle.kts');
const propsPath = join(androidDir, 'keystore.properties');
const iconsDir = resolve('src-tauri/icons/android');
const resDir = join(androidDir, 'app/src/main/res');

/**
 * tauri android init 写出的是 CLI 模板自带的默认启动图标，不会读取项目自己的 icons/android，
 * 所以这里按目录整体覆盖成仓库里的图标（含自适应图标配置与前景图）。
 */
function patchIcons() {
  if (!existsSync(iconsDir)) {
    console.log('未找到 src-tauri/icons/android，跳过图标覆盖');
    return;
  }
  mkdirSync(resDir, { recursive: true });
  let count = 0;
  for (const entry of readdirSync(iconsDir, { withFileTypes: true })) {
    const from = join(iconsDir, entry.name);
    if (entry.isDirectory()) {
      cpSync(from, join(resDir, entry.name), { recursive: true, force: true });
      count++;
    } else if (entry.name.endsWith('.png') || entry.name.endsWith('.xml')) {
      cpSync(from, join(resDir, entry.name), { force: true });
      count++;
    }
  }
  console.log(`已覆盖 Android 启动图标（${count} 项，来源 src-tauri/icons/android）`);
}

/** 权限与明文流量：应用要访问内嵌 127.0.0.1 服务，且上游源大量是 http:// */
function patchManifest() {
  if (!existsSync(manifestPath)) {
    console.error(`未找到 ${manifestPath}，请先执行 pnpm exec tauri android init`);
    process.exit(1);
  }
  let xml = readFileSync(manifestPath, 'utf8');

  // 模板里只有 INTERNET，其余按功能补齐
  const extraPermissions = [
    'android.permission.ACCESS_NETWORK_STATE',
    'android.permission.WAKE_LOCK',
    'android.permission.WRITE_EXTERNAL_STORAGE',
    'android.permission.READ_EXTERNAL_STORAGE',
  ];
  for (const name of extraPermissions) {
    if (xml.includes(name)) continue;
    // Android 10 起下载走应用私有目录，存储权限只需兼容旧版本
    const maxSdk =
      name.includes('EXTERNAL_STORAGE') ? ' android:maxSdkVersion="28"' : '';
    const line = `    <uses-permission android:name="${name}"${maxSdk} />`;
    xml = xml.replace(
      /(<uses-permission android:name="android\.permission\.INTERNET"\s*\/>)/,
      `$1\n${line}`,
    );
  }

  // release 构建默认令 usesCleartextTraffic=false，会让 WebView 无法访问明文接口
  xml = xml.replace(
    /android:usesCleartextTraffic="\$\{usesCleartextTraffic\}"/,
    'android:usesCleartextTraffic="true"',
  );

  writeFileSync(manifestPath, xml);
  console.log('已补齐 Android 权限与明文流量配置');
}

function patchSigning() {
  const base64 = (process.env.ANDROID_SIGNING_KEY_JKS_BASE64 || process.env.ANDROID_KEY_BASE64 || '').trim();
  if (!base64) {
    console.log('未提供签名密钥（ANDROID_SIGNING_KEY_JKS_BASE64 / ANDROID_KEY_BASE64），跳过签名配置');
    return;
  }
  if (!existsSync(gradlePath)) {
    console.error(`未找到 ${gradlePath}，请先执行 pnpm exec tauri android init`);
    process.exit(1);
  }

  const storePassword = process.env.ANDROID_KEYSTORE_PASSWORD || '';
  if (!storePassword) {
    console.error('缺少 ANDROID_KEYSTORE_PASSWORD');
    process.exit(1);
  }
  const keyPassword = process.env.ANDROID_KEY_PASSWORD || storePassword;
  const alias = process.env.ANDROID_KEY_ALIAS || 'upload';

  // 1. 落地 keystore 文件
  const storeFile = process.env.ANDROID_KEYSTORE_FILE || join(process.env.RUNNER_TEMP || tmpdir(), 'upload-keystore.jks');
  mkdirSync(dirname(storeFile), { recursive: true });
  writeFileSync(storeFile, Buffer.from(base64, 'base64'));

  // 2. 写 keystore.properties（Gradle 从这里读路径与密码）
  writeFileSync(
    propsPath,
    `storeFile=${storeFile}\nkeyAlias=${alias}\npassword=${storePassword}\nkeyPassword=${keyPassword}\n`,
  );

  // 3. 幂等注入 Gradle 签名配置（重复执行不会重复插入）
  let gradle = readFileSync(gradlePath, 'utf8');

  if (!gradle.includes('import java.io.FileInputStream')) {
    gradle = gradle.replace(
      /^import java\.util\.Properties$/m,
      'import java.io.FileInputStream\nimport java.util.Properties',
    );
  }

  if (!gradle.includes('signingConfigs')) {
    const signingConfigs = `    signingConfigs {
        create("release") {
            val keystoreFile = rootProject.file("keystore.properties")
            val keystoreProps = Properties()
            if (keystoreFile.exists()) {
                keystoreProps.load(FileInputStream(keystoreFile))
            }
            keyAlias = keystoreProps["keyAlias"] as String
            keyPassword = keystoreProps["keyPassword"] as String
            storeFile = file(keystoreProps["storeFile"] as String)
            storePassword = keystoreProps["password"] as String
        }
    }
`;
    gradle = gradle.replace(/(\n[ \t]*buildTypes[ \t]*\{)/, `\n${signingConfigs}$1`);
  }

  if (!gradle.includes('signingConfig = signingConfigs.getByName("release")')) {
    gradle = gradle.replace(
      /(getByName\("release"\)[ \t]*\{)/,
      '$1\n            signingConfig = signingConfigs.getByName("release")',
    );
  }

  writeFileSync(gradlePath, gradle);
  console.log(`已配置 Android 签名：alias=${alias}, store=${storeFile}`);
}

patchManifest();
patchIcons();
patchSigning();
