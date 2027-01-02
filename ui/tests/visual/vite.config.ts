import { fileURLToPath } from 'node:url';
import { mergeConfig, type Plugin } from 'vite';
import base from '../../vite.config.ts';
import { PINNED_VERSION, VISUAL_SERVER_PORT } from './frame.ts';

const PACKAGE_FILE = fileURLToPath(new URL('../../package.json', import.meta.url));

function pinnedVersion(): Plugin {
  return {
    name: 'zutalk-visual-version',
    enforce: 'pre',
    transform(code, id) {
      if (id.split('?')[0] !== PACKAGE_FILE) return null;
      return { code: JSON.stringify({ ...JSON.parse(code), version: PINNED_VERSION }), map: null };
    },
  };
}

/**
 * The dev server behind a screenshot run: the ordinary interface on the stand-in bus, with file
 * watching and hot reload off so an edit made while a run is under way cannot change a page half-way.
 */
export default mergeConfig(base, {
  plugins: [pinnedVersion()],
  cacheDir: 'node_modules/.vite-visual',
  clearScreen: false,
  server: { host: '127.0.0.1', port: VISUAL_SERVER_PORT, strictPort: true, hmr: false, watch: null },
});
