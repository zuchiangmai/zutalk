import { CAPTIONS_HEIGHT_PX, CAPTIONS_WIDTH_PX } from './frame.ts';
import { test } from './stage.ts';

test('host', async ({ stage }) => {
  const { main, shot, press, pass } = stage;
  await press('主持一场');
  await pass(1_000);
  await shot('host');
  await press('放大二维码');
  await shot('host-qr');
  await stage.page.keyboard.press('Escape');
  await pass();
  await press('开始主持');
  await pass(12_000);
  await shot('host-live');
  await press('停止');
  await pass(5_000);
  await shot('host-result', main);
});

test('version', async ({ stage }) => {
  const { page, shot, press, pass } = stage;
  await press('版本与更新', page.getByRole('complementary'));
  await shot('version');
  await press('检查更新', page.locator('.version-panel'));
  await pass(2_000);
  await shot('version-checked');
  await page.keyboard.press('Escape');
  await pass(5_000);
  await page.keyboard.press('Alt+h');
  await pass();
  await shot('health');
});

test.describe('venue', () => {
  test.use({ entry: '/?view=venue' });

  test('venue', async ({ stage }) => {
    await stage.shot('venue');
  });
});

test.describe('captions window', () => {
  test.use({ entry: '/captions.html', viewport: { width: CAPTIONS_WIDTH_PX, height: CAPTIONS_HEIGHT_PX } });

  test('captions-window', async ({ stage }) => {
    await stage.pass(12_000);
    await stage.shot('captions-window');
  });
});
