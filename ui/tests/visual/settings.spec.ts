import { test, type Stage } from './stage.ts';

async function settings({ page, press }: Stage, section?: string | RegExp) {
  if (await page.getByRole('navigation', { name: '设置' }).count() === 0) await press('设置', page.getByRole('complementary'));
  if (section) await press(section, page.getByRole('navigation', { name: '设置' }));
}

test('settings', async ({ stage, theme }) => {
  const { main, shot, press } = stage;
  await settings(stage);
  await shot('settings-general');
  await press(theme === 'dark' ? '浅色' : '深色');
  await shot('settings-general-other-theme');

  await settings(stage, '账户');
  await shot('settings-account');
  await main.locator('summary').first().click();
  await stage.pass();
  await shot('settings-account-keys', main);

  await settings(stage, '关于');
  await shot('settings-about');
  await main.locator('summary').first().click();
  await stage.pass();
  await shot('settings-about-diagnostics', main);
});

test('settings-captions', async ({ stage }) => {
  await settings(stage, '字幕窗');
  await stage.shot('settings-captions');
  await stage.press('舞台');
  await stage.shot('settings-captions-stage', stage.main);
});

test('settings-knowledge', async ({ stage }) => {
  const { main, shot, press } = stage;
  await settings(stage, /知识库/);
  await shot('settings-knowledge');
  await press(/Book club/, main.getByRole('navigation', { name: '知识库' }));
  await shot('settings-knowledge-topic', main);
  await press('添加词');
  await shot('settings-knowledge-term', main);
});

test('settings-venue', async ({ stage }) => {
  await settings(stage, /驻地模式/);
  await stage.shot('settings-venue');
});

test('settings-outbound', async ({ stage }) => {
  const { main, shot, press } = stage;
  await settings(stage, '分享与归档');
  await shot('settings-outbound');
  await press(/Community kitchen/);
  await shot('settings-outbound-row', main);
});
