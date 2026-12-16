const { test, expect } = require('./fixtures');

test('automatically animates only the checking border without an opt-in', async ({ page, app }) => {
  let release;
  const pending = new Promise(resolve => { release = resolve; });
  const machines = app.fixture.machines;
  await page.route('**/api/machines/*/is-on', async route => {
    await pending;
    const path = decodeURIComponent(new URL(route.request().url()).pathname);
    const machine = machines.findIndex(({ mac }) => path.endsWith(`/${mac}/is-on`));
    await route.fulfill(machine === 2
      ? { status: 503, json: { error: 'Status unavailable' } }
      : { json: { is_on: machine === 0 } });
  });
  try {
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.goto(`${app.base}/machines`);
    const glyph = page.getByRole('img', { name: 'Checking...', exact: true }).first();
    const tip = glyph.locator('.trail-tip');
    const expectRunning = async () => {
      const playbackTime = () => tip.evaluate(el => {
        const orbit = el.getAnimations().find(a => a.animationName === 'machine-check-orbit');
        return orbit?.playState === 'running' && typeof orbit.currentTime === 'number'
          ? orbit.currentTime : -1;
      });
      await expect.poll(playbackTime).toBeGreaterThanOrEqual(0);
      const initialTime = await playbackTime();
      await expect.poll(playbackTime).toBeGreaterThan(initialTime);
    };
    const optIn = page.getByRole('checkbox', { name: 'Animate status checks', exact: true });
    await expect(optIn).toHaveCount(0);
    await expect(tip).toBeVisible();
    await expect(glyph).toHaveCSS('border-top-style', 'solid');
    await expect(tip).toHaveCSS('animation-duration', '2.3s');
    await expectRunning();
    // A discrete jump by a full perimeter changes the computed offset but looks stationary.
    for (const [quarter, expectedSide] of ['right', 'bottom', 'left', 'top'].entries()) {
      await glyph.evaluate(async (el, time) => {
        for (const animation of el.getAnimations({ subtree: true })) {
          animation.pause();
          await animation.ready;
          animation.currentTime = time;
        }
      }, quarter * 575);
      const frame = await glyph.screenshot();
      const litSide = await page.evaluate(async (encoded) => {
        const bytes = Uint8Array.from(atob(encoded), c => c.charCodeAt(0));
        const image = await createImageBitmap(new Blob([bytes], { type: 'image/png' }));
        const { width, height } = image;
        const ctx = new OffscreenCanvas(width, height).getContext('2d');
        ctx.drawImage(image, 0, 0);
        image.close();
        const { data } = ctx.getImageData(0, 0, width, height);
        const hits = { right: 0, bottom: 0, left: 0, top: 0 };
        for (let y = 0; y < height; y++) {
          for (let x = 0; x < width; x++) {
            const i = 4 * (y * width + x);
            if (Math.min(data[i], data[i + 1], data[i + 2]) <= 190) continue;
            if (x >= width - 5) hits.right++;
            if (y >= height - 5) hits.bottom++;
            if (x < 5) hits.left++;
            if (y < 5) hits.top++;
          }
        }
        return Object.keys(hits).find(side => hits[side] > 0 && hits[side] === Math.max(...Object.values(hits)));
      }, frame.toString('base64'));
      expect(litSide).toBe(expectedSide);
    }
    await expect(glyph.locator('.icon')).toHaveCSS('animation-name', 'none');
    await page.emulateMedia({ reducedMotion: 'no-preference' });
    await page.reload();
    await expect(tip).toHaveCSS('animation-name', 'machine-check-orbit');
    await expectRunning();
    await expect(optIn).toHaveCount(0);
  } finally {
    release();
  }
  for (const label of ['Online', 'Unreachable', 'Status unavailable']) {
    const glyph = page.getByRole('img', { name: label, exact: true });
    await expect(glyph).toBeVisible();
    await expect(glyph.locator('.machine-check-trail')).toHaveCount(0);
  }
});
