import type { Config } from 'tailwindcss';

export default {
  content: ['./index.html', './src/**/*.{js,ts,jsx,tsx}'],
  darkMode: 'class',
  theme: {
    extend: {
      colors: {
        background: '#0a0a0f',
        surface: '#14141c',
        'surface-hover': '#1c1c28',
        primary: '#3b82f6',
      },
    },
  },
  plugins: [],
} satisfies Config;
