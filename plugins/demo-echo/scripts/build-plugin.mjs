// demo-echo 插件打包脚本：cargo build → 收集产物 → 出 zip（win32）
import { execSync } from 'node:child_process';
import { cpSync, mkdirSync, existsSync, readFileSync, rmSync } from 'node:fs';
import { resolve, join } from 'node:path';
import AdmZip from 'adm-zip';

const root = resolve(import.meta.dirname, '..');
const coreDir = join(root, 'rust-core');
const stageDir = join(root, '.stage');
const distDir = join(root, 'dist');
const platform = process.platform === 'win32' ? 'win32' : null;
if (!platform) {
  console.error('当前只配置了 win32 打包，其他平台请扩展本脚本');
  process.exit(1);
}

console.log('[1/4] cargo build --release');
execSync('cargo build --release', { cwd: coreDir, stdio: 'inherit' });

const dllName = 'demo_echo_core.dll';
const dllSrc = join(coreDir, 'target', 'release', dllName);
if (!existsSync(dllSrc)) {
  console.error(`未找到构建产物 ${dllSrc}`);
  process.exit(1);
}

console.log('[2/4] 组装插件目录');
rmSync(stageDir, { recursive: true, force: true });
mkdirSync(join(stageDir, 'native'), { recursive: true });
cpSync(join(root, 'manifest.json'), join(stageDir, 'manifest.json'));
cpSync(join(root, 'webui'), join(stageDir, 'webui'), { recursive: true });
cpSync(dllSrc, join(stageDir, 'native', 'github_core.dll'));

console.log('[3/4] 读取版本号');
const manifest = JSON.parse(readFileSync(join(root, 'manifest.json'), 'utf8'));
const version = manifest.version;

console.log('[4/4] 打 zip');
mkdirSync(distDir, { recursive: true });
const zip = new AdmZip();
// addLocalFolder 递归保留目录结构（文件与子目录一并加入），第二参为 zip 内根目录
zip.addLocalFolder(stageDir, '');
const outPath = join(distDir, `demo-echo-${platform}-v${version}.zip`);
zip.writeZip(outPath);
rmSync(stageDir, { recursive: true, force: true });
console.log(`完成: ${outPath}`);
