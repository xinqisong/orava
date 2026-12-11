import js from '@eslint/js'
import reactHooks from 'eslint-plugin-react-hooks'
import reactRefresh from 'eslint-plugin-react-refresh'
import globals from 'globals'
import tseslint from 'typescript-eslint'

// 禁止在 TS/TSX 中硬编码颜色字面量（#rgb/#rrggbb、rgb()、hsl()、oklch() 等）
const COLOR_LITERAL_REGEX =
  '/(?:#(?:[0-9a-fA-F]{8}|[0-9a-fA-F]{6}|[0-9a-fA-F]{4}|[0-9a-fA-F]{3})(?![0-9a-fA-F])|\\b(?:rgba?|hsla?|oklch|oklab|lch|lab|hwb|color)\\s*\\()/i'

export default tseslint.config(
  {
    ignores: ['dist/**', 'src-tauri/**', 'node_modules/**'],
  },
  js.configs.recommended,
  {
    files: ['scripts/**/*.mjs', '*.config.mjs'],
    languageOptions: {
      globals: {
        ...globals.node,
      },
    },
  },
  {
    files: ['src/**/*.{ts,tsx}', 'vite.config.ts'],
    extends: [
      ...tseslint.configs.strictTypeChecked,
      reactHooks.configs.flat.recommended,
      reactRefresh.configs.vite,
    ],
    languageOptions: {
      ecmaVersion: 2022,
      globals: {
        ...globals.browser,
      },
      parserOptions: {
        projectService: true,
        tsconfigRootDir: import.meta.dirname,
      },
    },
    rules: {
      'no-restricted-imports': [
        'error',
        {
          paths: [
            {
              name: '@tauri-apps/api/core',
              importNames: ['invoke'],
              message: '禁止手写 invoke()，请统一通过 @/lib/ipc 调用生成的命令。',
            },
          ],
        },
      ],
      'no-restricted-syntax': [
        'error',
        {
          selector: `Literal[value=${COLOR_LITERAL_REGEX}]`,
          message: '禁止在 TS/TSX 中使用颜色字面量，请改用 src/styles/tokens.css 中的设计变量。',
        },
        {
          selector: `TemplateElement[value.raw=${COLOR_LITERAL_REGEX}]`,
          message: '禁止在 TS/TSX 中使用颜色字面量，请改用 src/styles/tokens.css 中的设计变量。',
        },
        {
          selector: 'JSXAttribute[name.name="dangerouslySetInnerHTML"]',
          message: '禁止使用 dangerouslySetInnerHTML（剪贴板富文本预览必须走 sandbox iframe）。',
        },
        {
          selector: 'Property[key.name="dangerouslySetInnerHTML"]',
          message: '禁止使用 dangerouslySetInnerHTML（剪贴板富文本预览必须走 sandbox iframe）。',
        },
        {
          selector: 'Property[key.value="dangerouslySetInnerHTML"]',
          message: '禁止使用 dangerouslySetInnerHTML（剪贴板富文本预览必须走 sandbox iframe）。',
        },
      ],
    },
  },
  {
    // tauri-specta 自动生成的绑定文件是唯一允许调用 Tauri invoke 的地方
    files: ['src/lib/ipc.ts'],
    rules: {
      'no-restricted-imports': 'off',
      '@typescript-eslint/no-explicit-any': 'off',
      '@typescript-eslint/no-unsafe-argument': 'off',
      '@typescript-eslint/no-unsafe-assignment': 'off',
      '@typescript-eslint/no-unsafe-call': 'off',
      '@typescript-eslint/no-unsafe-member-access': 'off',
      '@typescript-eslint/no-unsafe-return': 'off',
      '@typescript-eslint/no-unnecessary-condition': 'off',
      '@typescript-eslint/no-unnecessary-type-assertion': 'off',
      '@typescript-eslint/no-confusing-void-expression': 'off',
      '@typescript-eslint/no-unused-vars': 'off',
      '@typescript-eslint/ban-ts-comment': 'off',
      '@typescript-eslint/consistent-type-definitions': 'off',
      '@typescript-eslint/no-empty-object-type': 'off',
      '@typescript-eslint/no-redundant-type-constituents': 'off',
      '@typescript-eslint/restrict-template-expressions': 'off',
      '@typescript-eslint/unbound-method': 'off',
    },
  },
)
