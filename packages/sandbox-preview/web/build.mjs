import {createRequire} from 'node:module';
import {fileURLToPath,pathToFileURL} from 'node:url';
import path from 'node:path';
const here=path.dirname(fileURLToPath(import.meta.url));
const studio=path.resolve(here,'../../../apps/studio/web');
const require=createRequire(path.join(studio,'package.json'));
const {build}=await import(pathToFileURL(require.resolve('vite')).href);
const {default:react}=await import(pathToFileURL(require.resolve('@vitejs/plugin-react')).href);
const {default:tailwind}=await import(pathToFileURL(require.resolve('@tailwindcss/vite')).href);
await build({root:here,configFile:false,base:'/sandbox-previews/',plugins:[react(),tailwind()],resolve:{alias:{
  '@':path.join(studio,'src'),react:path.dirname(require.resolve('react/package.json')),'react-dom':path.dirname(require.resolve('react-dom/package.json')),
}},build:{outDir:path.join(here,'dist'),emptyOutDir:true}});
