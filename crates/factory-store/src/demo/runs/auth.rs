//! The two files in the auth review. The same lines drive the
//! tool call, the frozen patch and the totals in the Inbox.
use super::edits::Edit;

pub(super) fn files() -> Vec<Edit> {
    vec![
        Edit::replacement("src/auth/retry.ts", BEFORE, AFTER),
        Edit::replacement("src/auth/retry.test.ts", "", TESTS),
    ]
}

const BEFORE: &str = r#"import { send } from './transport';

export async function request(input: Request) {
  const response = await send(input);
  return response;
}"#;

const AFTER: &str = r#"import { send } from './transport';
import { metrics } from './metrics';

const safeMethods = new Set(['GET', 'HEAD', 'OPTIONS']);
const maxAttempts = 3;
const initialDelay = 100;
const maxDelay = 500;

function backoff(attempt: number) {
  const limit = Math.min(maxDelay, initialDelay * 2 ** attempt);
  return Math.floor(Math.random() * limit);
}

async function wait(ms: number) {
  return new Promise<void>(resolve => setTimeout(resolve, ms));
}

export async function request(input: Request) {
  if (!safeMethods.has(input.method)) {
    return send(input);
  }

  for (let attempt = 0; ; attempt++) {
    const response = await send(input.clone());
    if (response.status !== 503 || attempt + 1 >= maxAttempts) {
      return response;
    }

    await response.body?.cancel();
    const delay = backoff(attempt);
    metrics.increment('auth.retry', {
      attempt: attempt + 1,
      status: response.status,
      delay,
    });
    await wait(delay);
  }
}"#;

const TESTS: &str = r#"import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { send } from './transport';
import { metrics } from './metrics';
import { request } from './retry';

vi.mock('./transport');
vi.mock('./metrics');
const mockSend = vi.mocked(send);
const get = new Request('https://auth.example/session');

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(Math, 'random').mockReturnValue(0.5);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.clearAllMocks();
});

it('retries once when auth recovers', async () => {
  mockSend.mockResolvedValueOnce(new Response('', { status: 503 }));
  mockSend.mockResolvedValueOnce(new Response('ok'));

  const pending = request(get);
  await vi.advanceTimersByTimeAsync(49);
  expect(mockSend).toHaveBeenCalledTimes(1);
  await vi.advanceTimersByTimeAsync(1);
  expect((await pending).status).toBe(200);
  expect(metrics.increment).toHaveBeenCalledWith('auth.retry', {
    attempt: 1,
    status: 503,
    delay: 50,
  });
});

it('returns the last error after three attempts', async () => {
  mockSend.mockImplementation(async () => new Response(null, { status: 503 }));
  const pending = request(get);
  await vi.runAllTimersAsync();
  expect((await pending).status).toBe(503);
  expect(mockSend).toHaveBeenCalledTimes(3);
});

it('never repeats a POST', async () => {
  const post = new Request(get.url, { method: 'POST' });
  mockSend.mockResolvedValueOnce(new Response('', { status: 503 }));

  const response = await request(post);
  expect(response.status).toBe(503);
  expect(mockSend).toHaveBeenCalledTimes(1);
  expect(metrics.increment).not.toHaveBeenCalled();
});"#;
