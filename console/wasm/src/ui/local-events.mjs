// Transport adapter only. Fetch admission, origin, device and redirects are enforced by BrowserClient.
export async function consumeTaskEvents(response, emit) {
  const reader = response.body.getReader();
  const decoder = new TextDecoder();
  let pending = '', complete = false;
  try {
    for (;;) {
      const { value, done } = await reader.read();
      pending += decoder.decode(value, { stream: !done });
      let end;
      while ((end = pending.search(/\r?\n\r?\n/)) >= 0) {
        const frame = pending.slice(0, end);
        pending = pending.slice(end + (pending[end] === '\r' ? 4 : 2));
        const lines = frame.split(/\r?\n/);
        const event = lines.find(l => l.startsWith('event:'))?.slice(6).trim();
        const data = lines.filter(l => l.startsWith('data:')).map(l => l.slice(5).trimStart()).join('\n');
        if (event && data) emit(event, JSON.parse(data));
      }
      if (done) { complete = true; return; }
    }
  } finally {
    if (!complete) await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}
