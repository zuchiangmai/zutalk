import { test } from './stage.ts';

test('home', async ({ stage }) => {
  const { page, main, shot, press, pass } = stage;
  const choices = page.locator('.home-choices');
  await shot('home');

  await press('语言');
  await shot('home-languages', choices);
  await press('添加到字幕');
  await shot('home-languages-add', choices, page.getByRole('listbox', { name: '字幕' }));
  await page.keyboard.press('Escape');
  await pass();
  await press('语言');

  await press('音频输入');
  await shot('home-audio-input', choices, page.getByRole('menu', { name: '音频输入' }));
  await page.keyboard.press('Escape');
  await pass();

  await press('录音选项');
  await shot('home-options', choices);
  await press('录音选项');

  await press('驻地');
  await shot('home-venue', main);
});

test('home-collapsed', async ({ stage }) => {
  await stage.press('收起侧边栏', stage.page.getByRole('complementary'));
  await stage.shot('home-collapsed');
});

test.describe('first visit', () => {
  test.use({ stored: { 'zutalk.reports.v1': '' } });

  test('notice', async ({ stage }) => {
    await stage.shot('notice', stage.main);
  });
});
