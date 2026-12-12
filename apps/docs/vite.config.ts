import adapterStatic from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import tailwindcss from '@tailwindcss/vite';
import { svedocsPreprocess, svedocsSvelteExtensions } from 'svedocs/svelte';
import { svedocs } from 'svedocs/vite';
import { defineConfig } from 'vite';
import svedocsConfig from './svedocs.config.ts';

export default defineConfig({
  plugins: [
    svedocs({ config: svedocsConfig }),
    tailwindcss(),
    sveltekit({
      adapter: adapterStatic({ strict: false }),
      extensions: [...svedocsSvelteExtensions],
      preprocess: [vitePreprocess(), svedocsPreprocess()]
    })
  ],
  server: {
    proxy: {
      '/api/releases': {
        target: 'https://api.github.com',
        changeOrigin: true,
        rewrite: () => '/repos/backrunner/postgate/releases?per_page=20'
      }
    }
  }
});
