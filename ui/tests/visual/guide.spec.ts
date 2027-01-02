import { NARROW_WIDTH_PX, WINDOW_HEIGHT_PX } from './frame.ts';
import { test, type Stage } from './stage.ts';

async function openGuide({ page, press }: Stage) {
  await press('设置', page.getByRole('complementary'));
  await press('使用引导');
  return page.locator('.guide-dialog');
}

test('guide', async ({ stage }) => {
  const { page, shot, press, pass } = stage;
  const guide = await openGuide(stage);
  const choose = async (name: string) => {
    await guide.getByRole('combobox', { name }).click();
    await pass();
  };
  const close = async () => {
    await page.keyboard.press('Escape');
    await pass();
  };

  await shot('guide-welcome');
  await choose('界面语言');
  await shot('guide-welcome-language');
  await close();

  await press('下一步', guide);
  await shot('guide-audio');
  await choose('音频输入');
  await shot('guide-audio-input');
  await close();

  await press('下一步', guide);
  await shot('guide-captions');
  await choose('说的语言');
  await shot('guide-captions-spoken');
  await close();
  await choose('字幕语言');
  await shot('guide-captions-shown');
  await close();
  await press('仅录音', guide);
  await shot('guide-captions-off');
  await press('云端字幕', guide);

  await press('下一步', guide);
  await shot('guide-keys');

  await press('下一步', guide);
  await shot('guide-done');
});

test.describe('narrow', () => {
  test.use({ viewport: { width: NARROW_WIDTH_PX, height: WINDOW_HEIGHT_PX }, stored: { 'zutalk.sidebar.hidden': '1' } });

  test('guide-narrow', async ({ stage }) => {
    const { page, shot, press } = stage;
    await press('设置');
    await press('使用引导');
    const guide = page.locator('.guide-dialog');
    await shot('guide-welcome-narrow');
    await press('下一步', guide);
    await press('下一步', guide);
    await shot('guide-captions-narrow');
    await press('下一步', guide);
    await shot('guide-keys-narrow');
  });
});
