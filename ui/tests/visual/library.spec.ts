import { test } from './stage.ts';

const SEARCH_SETTLE_MS = 1_500;

test('library', async ({ stage }) => {
  const { page, main, recordings, shot, press, pass } = stage;
  const search = main.getByRole('searchbox');
  const look = async (words: string) => {
    await search.fill(words);
    await pass(SEARCH_SETTLE_MS);
  };

  await press(/全部录音/, recordings);
  await shot('library');

  await look('翻译');
  await shot('library-search', main);
  await look('zzzz');
  await shot('library-search-none', main);
  await look('');

  await main.getByRole('combobox', { name: '排序' }).selectOption({ index: 2 });
  await pass();
  await shot('library-sorted', main);
  await main.getByRole('combobox', { name: '排序' }).selectOption({ index: 0 });
  await pass();

  await press('草稿');
  await shot('library-filtered', main);
  await press('草稿');

  await press('更多');
  await shot('library-row-menu', main);
  await page.getByRole('menuitem', { name: '重命名' }).click();
  await pass();
  await shot('library-rename', main);
  await page.keyboard.press('Escape');
  await pass();

  await press('更多');
  await page.getByRole('menuitem', { name: '删除' }).click();
  await pass();
  await shot('library-deleted', main);
});

test('palette', async ({ stage }) => {
  const { page, shot, pass } = stage;
  await page.keyboard.press('Meta+k');
  await pass();
  await shot('palette');
  await page.keyboard.type('翻译');
  await pass(SEARCH_SETTLE_MS);
  await shot('palette-search');
  await page.getByRole('searchbox').fill('zzzz');
  await pass(SEARCH_SETTLE_MS);
  await shot('palette-search-none');
});
