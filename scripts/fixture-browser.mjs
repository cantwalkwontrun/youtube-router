import { chromium, firefox } from 'playwright';

// Playwright owns a temporary profile. Never attach to the user's browser.
export function launchFixtureBrowser(engine = process.env.YT_SUITE_TEST_BROWSER || 'firefox') {
  switch (engine) {
    case 'firefox': return firefox.launch({ headless: true });
    case 'chrome': return chromium.launch({ channel: 'chrome', headless: true });
    default: throw new Error('Choose firefox or chrome for the isolated UI checks.');
  }
}
