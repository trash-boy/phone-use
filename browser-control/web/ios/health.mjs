// Readiness describes device health; a degraded executor may still accept requests.
export function iosHealth(status, ddi) {
  const prepare = status?.state === "ready";
  const healthy = ddi.ok && prepare;
  const reason = !ddi.ok ? ddi.error : status?.error || "iOS executor is not ready";
  return {
    type: healthy ? "ready" : "state",
    ...(healthy ? {} : { state: "degraded", message: reason }),
    detail: {
      ddi: ddi.ok,
      prepare,
      wda: status?.native === false ? prepare : null,
      ...(healthy ? {} : { reason }),
    },
  };
}

export function healthPublisher(send, ddi) {
  let previous = "";
  return (status) => {
    const event = iosHealth(status, ddi);
    const current = JSON.stringify(event);
    if (current !== previous) { send(event); previous = current; }
    return event;
  };
}
