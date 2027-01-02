import { NARROW_WIDTH_PX, WINDOW_HEIGHT_PX } from './frame.ts';
import { test } from './stage.ts';

const CONNECTING_MS = 250;
const TALK_MS = 12_000;

test('live', async ({ stage }) => {
  const { page, main, shot, press, pass } = stage;
  const capsule = page.locator('.capsule');
  const tools = page.locator('.live-tools');

  await main.getByRole('button', { name: '开始录音' }).first().click();
  await pass(CONNECTING_MS);
  await shot('live-connecting');
  await capsule.locator('button.monitor-captions').click();
  await pass(CONNECTING_MS);
  await shot('live-caption-status', capsule, page.locator('.monitor-detail'));
  await page.keyboard.press('Escape');

  await pass(TALK_MS);
  await shot('live');

  await capsule.getByRole('button', { name: /系统默认/ }).click();
  await pass();
  await shot('live-input', capsule, page.getByRole('menu', { name: '音频输入' }));
  await page.keyboard.press('Escape');
  await pass();

  await press('字幕显示');
  await shot('live-display', tools, page.getByRole('group', { name: '字幕显示' }));
  await press('叠放');
  await page.keyboard.press('Escape');
  await pass();
  await shot('live-stacked', main);

  await press('笔记');
  await shot('live-notes', main);
  await press('笔记');

  await press('标记');
  await press('暂停');
  await pass(2_000);
  await shot('live-paused', main);

  await press('停止');
  await shot('result-refining');
  await pass(5_000);
  await shot('result', main);
});

test('live-audio-only', async ({ stage }) => {
  const { main, shot, press, pass } = stage;
  await press('语言');
  await main.getByRole('group', { name: '语言' }).getByRole('button', { name: '云端字幕' }).click();
  await pass();
  await shot('home-audio-only', main);
  await main.getByRole('button', { name: '开始录音' }).first().click();
  await pass(TALK_MS);
  await shot('live-audio-only', main);
});

test.describe('narrow', () => {
  test.use({ viewport: { width: NARROW_WIDTH_PX, height: WINDOW_HEIGHT_PX }, stored: { 'zutalk.sidebar.hidden': '1' } });

  test('live-narrow', async ({ stage }) => {
    const { page, main, shot, pass } = stage;
    await shot('home-narrow');
    await main.getByRole('button', { name: '开始录音' }).first().click();
    await pass(TALK_MS);
    await shot('live-narrow');
    await page.locator('.capsule').getByRole('button', { name: /系统默认/ }).click();
    await pass();
    await shot('live-input-narrow');
  });
});
