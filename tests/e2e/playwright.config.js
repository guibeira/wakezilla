const { defineConfig } = require('@playwright/test');
const path = require('node:path');

module.exports = defineConfig({
  testDir: __dirname,
  testMatch: '*.spec.js',
  fullyParallel: false,
  workers: 1,
  timeout: 120_000,
  expect: { timeout: 15_000 },
  forbidOnly: !!process.env.CI,
  outputDir: path.resolve(__dirname, '../../target/playwright-results'),
  reporter: [
    ['list'],
    ['html', { outputFolder: path.resolve(__dirname, '../../target/playwright-report'), open: 'never' }],
  ],
  use: {
    browserName: 'chromium',
    locale: 'en-US',
    timezoneId: 'America/Sao_Paulo',
    screenshot: 'only-on-failure',
    trace: 'retain-on-failure',
  },
  projects: [
    { name: 'desktop', use: { viewport: { width: 1440, height: 1000 } } },
    { name: 'mobile', testIgnore: 'onboarding.spec.js', use: { viewport: { width: 390, height: 844 } } },
    { name: 'compact', testIgnore: 'onboarding.spec.js', use: { viewport: { width: 320, height: 844 } } },
    { name: 'wide', testMatch: 'activity.spec.js', use: { viewport: { width: 1920, height: 1080 } } },
    { name: 'tablet', testMatch: 'activity.spec.js', use: { viewport: { width: 768, height: 1024 } } },
  ],
});
