import test from 'node:test';
import assert from 'node:assert/strict';
import { QueryClient, QueryObserver } from '@tanstack/query-core';

const wait = (ms = 20) => new Promise(resolve => setTimeout(resolve, ms));

test('setQueryData(key, null) on 403 refusal keeps error state and prevents refetch on re-render', async () => {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const queryKey = ['settings', 'org-1', '', 'user-1', 'providers'];
  let fetchCount = 0;

  const makeOptions = () =>
    queryClient.defaultQueryOptions({
      queryKey,
      staleTime: 30_000,
      retry: false,
      queryFn: async () => {
        fetchCount += 1;
        const refusal = Object.assign(new Error('Forbidden'), { status: 403 });
        queryClient.setQueryData(queryKey, null);
        throw refusal;
      },
    });

  const observer = new QueryObserver(queryClient, makeOptions());
  const unsubscribe = observer.subscribe(() => {});

  try {
    await wait();
    assert.equal(fetchCount, 1);
    assert.equal(observer.getCurrentResult().status, 'error');
    assert.equal(observer.getCurrentResult().data, null);
    assert.equal(queryClient.getQueryData(queryKey) != null, false);

    // Simulate subsequent React renders calling useBaseQuery's observer.setOptions(defaultedOptions)
    observer.setOptions(makeOptions());
    await wait();
    observer.setOptions(makeOptions());
    await wait();

    assert.equal(fetchCount, 1, 'subsequent re-renders must not trigger duplicate 403 fetches');
    assert.equal(observer.getCurrentResult().status, 'error');
    assert.equal(observer.getCurrentResult().data, null);
  } finally {
    unsubscribe();
    queryClient.clear();
  }
});

test('setQueryData(key, null) on 403 refusal clears previously cached data without refetch storm', async () => {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  const queryKey = ['settings', 'org-1', '', 'user-1', 'alerts'];
  queryClient.setQueryData(queryKey, { items: ['existing'] });
  assert.equal(queryClient.getQueryData(queryKey) != null, true);

  let fetchCount = 0;
  const makeOptions = () =>
    queryClient.defaultQueryOptions({
      queryKey,
      staleTime: 0,
      retry: false,
      queryFn: async () => {
        fetchCount += 1;
        const refusal = Object.assign(new Error('Forbidden'), { status: 403 });
        queryClient.setQueryData(queryKey, null);
        throw refusal;
      },
    });

  const observer = new QueryObserver(queryClient, makeOptions());
  const unsubscribe = observer.subscribe(() => {});

  try {
    await wait();
    assert.equal(fetchCount, 1);
    assert.equal(observer.getCurrentResult().status, 'error');
    assert.equal(observer.getCurrentResult().data, null);
    assert.equal(queryClient.getQueryData(queryKey) != null, false);

    // Subsequent re-renders must stay in error state with null data and not re-fetch
    observer.setOptions(makeOptions());
    await wait();
    observer.setOptions(makeOptions());
    await wait();

    assert.equal(fetchCount, 1);
    assert.equal(observer.getCurrentResult().status, 'error');
    assert.equal(observer.getCurrentResult().data, null);
  } finally {
    unsubscribe();
    queryClient.clear();
  }
});
