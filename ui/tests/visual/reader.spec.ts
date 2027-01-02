import { NARROW_WIDTH_PX, WINDOW_HEIGHT_PX } from './frame.ts';
import { expect, test, type Stage } from './stage.ts';

const LISTEN_MS = 7_000;
const HOLD_FILE_MS = 1_750;
const FILE_GRACE_MS = 8_000;
const FILE_FAULT_MS = 1_500;

async function read({ recordings, pass }: Stage, title: RegExp) {
  await recordings.getByRole('button', { name: title }).click();
  await pass(1_500);
}

test('reader', async ({ stage }) => {
  const { page, main, shot, press, pass } = stage;
  const head = page.locator('.title-row');
  const player = page.locator('.audio-overview');
  const actions = page.locator('.reader-actions');
  const close = async () => {
    await page.keyboard.press('Escape');
    await pass();
  };

  await read(stage, /Book club/);
  await shot('reader');

  await press('播放');
  await pass(LISTEN_MS);
  await shot('reader-playing', head, player);
  await player.getByRole('button').first().click();
  await pass();
  await shot('reader-paused', head, player);

  await press('阅读选项');
  await shot('reader-options', actions, page.getByRole('group', { name: '阅读选项' }));
  await close();

  await press('导出');
  await shot('reader-export', actions, page.getByRole('menu'));
  await close();

  await press('更多', head);
  await shot('reader-more', head, page.getByRole('menu'));
  await close();

  await press('换一个标题');
  await shot('reader-titles', main);
  await close();
});

test('reader-find', async ({ stage }) => {
  const { page, main, shot, press, pass } = stage;
  await read(stage, /Book club/);
  await press('在这场录音里查找');
  await page.keyboard.type('翻译');
  await pass(1_000);
  await shot('reader-find', main);
  await page.keyboard.press('Enter');
  await pass();
  await shot('reader-find-next', main);
  await page.keyboard.press('Escape');
  await press('在这场录音里查找');
  await page.keyboard.type('zzzz');
  await pass(1_000);
  await shot('reader-find-none', page.locator('.reader-actions'), page.locator('.find-bar'));
});

test('reader-selection', async ({ stage }) => {
  const { page, main, shot, pass } = stage;
  await read(stage, /Book club/);
  const line = await page.locator('.said').first().boundingBox();
  if (!line) throw new Error('no line to select');
  const y = line.y + line.height / 2;
  await page.mouse.move(line.x + 4, y);
  await page.mouse.down();
  await page.mouse.move(line.x + 120, y, { steps: 6 });
  await page.mouse.up();
  await pass();
  await shot('reader-selection', main);
  await page.getByRole('toolbar').getByRole('button', { name: /知识库/ }).click();
  await pass();
  await shot('reader-remember', main);
});

test('reader-filing', async ({ stage }) => {
  const { page, main, recordings, shot, press, pass } = stage;
  await read(stage, /Book club/);
  await press(/交到活动/);
  await pass(1_000);
  await shot('reader-filing', main);
  await press('活动');
  await shot('reader-filing-events', main);
  await page.keyboard.press('Escape');
  await pass();
  await press('笔记');
  await shot('reader-notes', main);
  await press('文字稿');

  await press('换城');
  await main.getByRole('textbox', { name: '城' }).fill('offline.example');
  await press('读取日历');
  await pass(1_000);
  await expect(main.getByText(/连不上这个地址/)).toBeVisible();
  await shot('reader-filing-error', main);

  await main.getByRole('textbox', { name: '城' }).fill('full.example');
  await press('读取日历');
  await pass(1_000);
  await press('活动');
  await page.getByRole('option', { name: /Open mic/ }).click();
  await pass();
  const hold = main.getByRole('button', { name: '按住交出' });
  const box = await hold.boundingBox();
  if (!box) throw new Error('missing hold-to-file button');
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.down();
  await pass(HOLD_FILE_MS);
  await page.mouse.up();
  await pass(FILE_GRACE_MS);
  await recordings.getByRole('button', { name: /全部录音/ }).click();
  await pass(FILE_FAULT_MS);
  await expect(page.locator('.toast')).toContainText('用完了');
  await shot('notice-error');
});

test('reader-faults', async ({ stage }) => {
  const { main, shot, press } = stage;
  await read(stage, /Field interview/);
  await shot('reader-unrefined');
  await press('播放');
  await stage.pass(1_500);
  await shot('reader-play-failed', main);

  await read(stage, /Design review/);
  await shot('reader-no-audio');

  await read(stage, /草稿/);
  await shot('reader-draft');

  await read(stage, /Community kitchen/);
  await shot('reader-filed');
});

test('reader-narrow', async ({ stage }) => {
  const { page, shot, press, pass } = stage;
  await read(stage, /Book club/);
  await press('收起侧边栏', page.getByRole('complementary'));
  await page.setViewportSize({ width: NARROW_WIDTH_PX, height: WINDOW_HEIGHT_PX });
  await pass();
  await shot('reader-narrow');
  await press('在这场录音里查找');
  await page.keyboard.type('翻译');
  await pass(1_000);
  await shot('reader-find-narrow');
});
