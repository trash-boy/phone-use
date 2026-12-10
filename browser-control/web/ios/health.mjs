// Readiness describes device health; a degraded executor may still accept requests.
export function iosHealth(status, ddi) {
  const prepare = status?.state === "ready";
  const healthy = ddi.ok && prepare;
  const supervisor = status?.supervisor;
  const reason = !ddi.ok ? ddi.error : supervisor?.reason || status?.error || "iOS executor is not ready";
  return {
    type: healthy ? "ready" : "state",
    ...(healthy ? {} : { state: supervisor?.phase === "failed" ? "failed" : "degraded", message: reason }),
    detail: {
      ...(supervisor ? { supervisor } : {}),
      ddi: ddi.ok,
      prepare,
      wda: status?.native === false ? prepare : null,
      ...(healthy ? {} : { reason }),
    },
  };
}

export function healthPublisher(send, ddi, { announceReady = false } = {}) {
  let previous = "";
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
      send({ type: "health_updated", snapshot });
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
