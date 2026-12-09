globalThis.__smokeTlaStarted = true;
await new Promise(function (resolve) { setTimeout(resolve, 20); });
export const late = 'after-timer';
