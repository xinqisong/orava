/** @type {import('stylelint').Config} */
export default {
  extends: ['stylelint-config-standard'],
  rules: {
    // Tailwind v4 指令支持
    'at-rule-no-unknown': [
      true,
      {
        ignoreAtRules: [
          'theme',
          'source',
          'utility',
          'variant',
          'custom-variant',
          'apply',
          'reference',
        ],
      },
    ],
    'import-notation': 'string',
    'custom-property-empty-line-before': null,
    // 与 docs/ui-design.md 中的 OKLCH 数值写法保持一致（如 oklch(0.97 0.006 70 / 0.72)）
    'lightness-notation': 'number',
    'hue-degree-notation': 'number',
    'alpha-value-notation': 'number',
    // 除 tokens.css 外禁止一切颜色字面量
    'color-no-hex': true,
    'color-named': 'never',
    'function-disallowed-list': [
      'rgb',
      'rgba',
      'hsl',
      'hsla',
      'hwb',
      'lab',
      'lch',
      'oklab',
      'oklch',
      'color',
      'color-mix',
    ],
  },
  overrides: [
    {
      files: ['src/styles/tokens.css'],
      rules: {
        'color-no-hex': null,
        'color-named': null,
        'function-disallowed-list': null,
      },
    },
  ],
}
