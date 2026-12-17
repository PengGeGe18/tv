#!/usr/bin/env node
// 给 `tauri android init` 生成的 Gradle 工程注入 release 签名配置。
// Tauri 2 不读取签名环境变量，只认 gen/android/keystore.properties + app/build.gradle.kts 里的 signingConfigs，
// 所以每次 init 之后跑一遍本脚本（CI 与本地构建通用）。
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { tmpdir } from 'node:os';

const androidDir = resolve('src-tauri/gen/android');
const gradlePath = join(androidDir, 'app/build.gradle.kts');
const propsPath = join(androidDir, 'keystore.properties');

const base64 = (process.env.ANDROID_SIGNING_KEY_JKS_BASE64 || process.env.ANDROID_KEY_BASE64 || '').trim();
if (!base64) {
  console.log('未提供签名密钥（ANDROID_SIGNING_KEY_JKS_BASE64 / ANDROID_KEY_BASE64），跳过签名配置');
  process.exit(0);
}
if (!existsSync(gradlePath)) {
  console.error(`未找到 ${gradlePath}，请先执行 pnpm exec tauri android init`);
  process.exit(1);
}

// 1. 落地 keystore 文件
const storeFile = process.env.ANDROID_KEYSTORE_FILE || join(process.env.RUNNER_TEMP || tmpdir(), 'upload-keystore.jks');
mkdirSync(dirname(storeFile), { recursive: true });
writeFileSync(storeFile, Buffer.from(base64, 'base64'));

// 2. 写 keystore.properties（Gradle 从这里读路径与密码）
const storePassword = process.env.ANDROID_KEYSTORE_PASSWORD || '';
const keyPassword = process.env.ANDROID_KEY_PASSWORD || storePassword;
const alias = process.env.ANDROID_KEY_ALIAS || 'upload';
if (!storePassword) {
  console.error('缺少 ANDROID_KEYSTORE_PASSWORD');
  process.exit(1);
}
writeFileSync(
  propsPath,
  `storeFile=${storeFile}\nkeyAlias=${alias}\npassword=${storePassword}\nkeyPassword=${keyPassword}\n`,
);

// 3. 幂等注入 Gradle 签名配置（重复执行不会重复插入）
let gradle = readFileSync(gradlePath, 'utf8');

if (!gradle.includes('import java.io.FileInputStream')) {
  gradle = gradle.replace(/^import java\.util\.Properties$/m, 'import java.io.FileInputStream\nimport java.util.Properties');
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
