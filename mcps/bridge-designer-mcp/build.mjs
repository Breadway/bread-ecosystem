import { build } from 'esbuild';
import tsc from 'esbuild-plugin-tsc';
import { resolve } from 'node:path';

await build({
  bundle: true, platform: 'node', format: 'cjs', target: 'node22',
  nodePaths: [resolve('node_modules')], plugins: [tsc()],
  entryPoints: ['src/index.ts'], outfile: 'dist/index.cjs',
  banner: {js: '#!/usr/bin/env node'},
});
