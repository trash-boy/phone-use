// Readiness describes device health; a degraded executor may still accept requests.
export function iosHealth(status, ddi) {
  const prepare = status?.state === "ready";
  const healthy = ddi.ok && prepare;
  const supervisor = status?.supervisor;
  const reason = !ddi.ok ? ddi.error : supervisor?.reason || status?.error || "iOS executor is not ready";
  return {
    type: healthy ? "ready" : "state",
    ...(healthy ? {} : { state: ["failed", "needs_human"].includes(supervisor?.phase) ? supervisor.phase : "degraded", message: reason }),
    detail: {
      ...(supervisor ? { supervisor } : {}),
      ddi: ddi.ok,
      prepare,
      wda: status?.native === false ? prepare : null,
      ...(healthy ? {} : { reason }),
    },
  };
}

export function healthPublisher(send, ddi, { announceReady = false, now = () => performance.now() } = {}) {
  let previous = "";
  let previousHealth = "", previousProducer = "", publishedAt = -Infinity, revision = 0;
  let reportedReady = false;
  return (status) => {
    const event = iosHealth(status, ddi);
    const current = JSON.stringify(event);
    // The full M1 snapshot carries the producer revision; publish it even when the display is unchanged.
    if (status?.health) {
      const snapshot = ddi.ok ? status.health : {
        ...status.health, device: "unavailable",
        capabilities: { ...status.health.capabilities, entries: Object.fromEntries(
          Object.entries(status.health.capabilities.entries || {}).map(([id, entry]) => [id, {
            ...entry, availability: "unavailable", reason: ddi.error,
            ...(id === "wda" ? { constraints: { ...entry.constraints, phase: "needs_human" } } : {}),
          }]),
        ) },
      };
      // DDI is a host capability overlay. Its recovery must advance the wire revision even if
      // the Rust supervisor has not changed; subsequent producer revisions must remain monotonic.
      const producer = JSON.stringify(snapshot);
      if (producer !== previousProducer) {
        revision = Math.max(snapshot.revision || 0, previousProducer ? revision + 1 : 0);
        previousProducer = producer;
      }
      const wire = { ...snapshot, revision,
        ...(snapshot.capabilities ? { capabilities: { ...snapshot.capabilities, revision } } : {}) };
      const key = JSON.stringify([wire, event.type, event.state, event.message]);
      const at = now();
      if (key !== previousHealth || at - publishedAt >= 2000) {
        send({ type: "health_updated", snapshot: wire });
        previousHealth = key; publishedAt = at;
      }
      // Establish browser readiness explicitly once; later readiness follows revisioned health.
      if (announceReady && !reportedReady && event.type === "ready") {
        reportedReady = true;
        send(event);
      }
      previous = current;
      return event;
    }
    if (current !== previous) { send(event); previous = current; }
    return event;
  };
}
