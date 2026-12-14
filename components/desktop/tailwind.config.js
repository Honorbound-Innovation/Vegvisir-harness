/** @type {import('tailwindcss').Config} */
export default {
  content: ['./index.html', './src/**/*.{ts,tsx,js,jsx}'],
  theme: {
    extend: {
      colors: {
        vv: {
          bg: 'rgb(var(--vv-bg) / <alpha-value>)',
          bg2: 'rgb(var(--vv-bg) / <alpha-value>)',
          rail: 'rgb(var(--vv-rail) / <alpha-value>)',
          panel: 'rgb(var(--vv-panel) / <alpha-value>)',
          panel2: 'rgb(var(--vv-raised) / <alpha-value>)',
          line: 'rgb(var(--vv-edge) / <alpha-value>)',
          line2: 'rgb(var(--vv-dim) / <alpha-value>)',
          text: 'rgb(var(--vv-fg) / <alpha-value>)',
          muted: 'rgb(var(--vv-muted) / <alpha-value>)',
          dim: 'rgb(var(--vv-dim) / <alpha-value>)',
          cyan: 'rgb(var(--vv-accent) / <alpha-value>)',
          cyan2: 'rgb(var(--vv-accent) / <alpha-value>)',
          green: 'rgb(var(--vv-green) / <alpha-value>)',
          amber: 'rgb(var(--vv-amber) / <alpha-value>)',
          red: 'rgb(var(--vv-red) / <alpha-value>)',
          pink: 'rgb(var(--vv-purple) / <alpha-value>)',
          inset: 'rgb(var(--vv-inset) / <alpha-value>)',
        },
      },
      boxShadow: {
        glow: '0 0 0 1px rgb(var(--vv-accent) / 0.35), 0 0 34px rgb(var(--vv-accent) / 0.12)',
        danger: '0 0 0 1px rgba(255,79,109,0.35), 0 0 34px rgba(255,79,109,0.10)',
      },
      fontFamily: {
        sans: ['Manrope Variable', 'ui-sans-serif', 'system-ui', 'sans-serif'],
        mono: ['JetBrains Mono Variable', 'SFMono-Regular', 'ui-monospace', 'monospace'],
      },
      backgroundImage: {
        'vv-radial': 'radial-gradient(circle at 50% 0%, rgb(var(--vv-accent) / 0.09), transparent 34rem)',
        'vv-grid': 'linear-gradient(rgb(var(--vv-fg) / 0.045) 1px, transparent 1px), linear-gradient(90deg, rgb(var(--vv-fg) / 0.045) 1px, transparent 1px)',
      },
    },
  },
  plugins: [],
};
