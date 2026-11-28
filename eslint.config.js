import js from '@eslint/js';
import globals from 'globals';
import tseslint from 'typescript-eslint';
import reactHooks from 'eslint-plugin-react-hooks';

export default tseslint.config(
  { ignores: ['dist', 'src-tauri', 'node_modules', 'mobile/.expo', 'mobile/android', 'mobile/ios'] },

  // Renderer source.
  {
    extends: [js.configs.recommended, ...tseslint.configs.recommendedTypeChecked],
    files: ['src/**/*.{ts,tsx}', 'packages/**/*.ts'],
    languageOptions: {
      ecmaVersion: 2022,
      globals: globals.browser,
      parserOptions: {
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
    plugins: { 'react-hooks': reactHooks },
    rules: {
      ...reactHooks.configs.recommended.rules,
      '@typescript-eslint/consistent-type-imports': 'error',
      '@typescript-eslint/no-unused-vars': ['error', { argsIgnorePattern: '^_' }],
      // The renderer must never hold provider credentials. Anything that reaches
      // for an environment here is a bug, not a style choice.
      'no-restricted-globals': [
        'error',
        { name: 'process', message: 'The renderer has no environment access. Ask the Rust backend over IPC.' },
      ],
    },
  },

  // The Android companion.
  //
  // A separate block from the renderer for one reason that matters: it runs on
  // React Native, not in a browser. Giving it `globals.browser` would let a
  // `document` or `localStorage` reference lint clean and then fail on a
  // device, which is the worst place to find out. `projectService` picks up
  // `mobile/tsconfig.json` on its own, so the type-aware rules use the app's
  // own settings.
  {
    extends: [js.configs.recommended, ...tseslint.configs.recommendedTypeChecked],
    files: ['mobile/**/*.{ts,tsx}'],
    ignores: ['mobile/*.config.ts'],
    languageOptions: {
      ecmaVersion: 2022,
      globals: {
        ...globals.es2021,
        // What React Native actually provides.
        console: 'readonly',
        fetch: 'readonly',
        WebSocket: 'readonly',
        URL: 'readonly',
        URLSearchParams: 'readonly',
        setTimeout: 'readonly',
        clearTimeout: 'readonly',
        setInterval: 'readonly',
        clearInterval: 'readonly',
        __DEV__: 'readonly',
      },
      parserOptions: {
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
    plugins: { 'react-hooks': reactHooks },
    rules: {
      ...reactHooks.configs.recommended.rules,
      '@typescript-eslint/consistent-type-imports': 'error',
      '@typescript-eslint/no-unused-vars': ['error', { argsIgnorePattern: '^_' }],
    },
  },

  // Expo tooling: app.config.ts, and the config plugin, both run in Node at
  // build time rather than on a device.
  {
    extends: [js.configs.recommended, ...tseslint.configs.recommended],
    files: ['mobile/*.config.{ts,js}', 'mobile/plugins/**/*.js'],
    languageOptions: {
      ecmaVersion: 2022,
      globals: globals.node,
      sourceType: 'commonjs',
    },
    rules: {
      '@typescript-eslint/no-require-imports': 'off',
    },
  },

  // Build/tooling config at the repo root runs in Node.
  {
    extends: [js.configs.recommended, ...tseslint.configs.recommended],
    files: ['*.ts', '*.js'],
    languageOptions: {
      ecmaVersion: 2022,
      globals: globals.node,
    },
  },
);
