/** @type {import('tailwindcss').Config} */
export default {
  content: ['./index.html', './src/**/*.{ts,tsx,js,jsx}'],
  theme: {
    extend: {
      colors: {
        vv: {
          bg: '#101517',
          bg2: '#101517',
          rail: '#141b1d',
          panel: '#192123',
          panel2: '#1f282a',
          line: 'rgba(255,255,255,0.095)',
          line2: 'rgba(255,255,255,0.16)',
          text: '#ECEFF4',
          muted: '#a4b4b6',
          dim: '#88999b',
          cyan: '#86dfc4',
          cyan2: '#409b89',
          green: '#5EE0B5',
          amber: '#F0B45B',
          red: '#FF4F6D',
          pink: '#d6675a',
        },
      },
      boxShadow: {
        glow: '0 0 0 1px rgba(117,215,255,0.35), 0 0 34px rgba(117,215,255,0.12)',
        danger: '0 0 0 1px rgba(255,79,109,0.35), 0 0 34px rgba(255,79,109,0.10)',
      },
      fontFamily: {
        sans: ['Manrope Variable', 'ui-sans-serif', 'system-ui', 'sans-serif'],
        mono: ['JetBrains Mono Variable', 'SFMono-Regular', 'ui-monospace', 'monospace'],
      },
      backgroundImage: {
        'vv-radial': 'radial-gradient(circle at 50% 0%, rgba(117,215,255,0.09), transparent 34rem)',
        'vv-grid': 'linear-gradient(rgba(255,255,255,0.018) 1px, transparent 1px), linear-gradient(90deg, rgba(255,255,255,0.018) 1px, transparent 1px)',
      },
    },
  },
  plugins: [],
};
