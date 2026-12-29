// Shows notifications from Dar while no page is open. Registered by the apps that send them.
addEventListener('push', event => event.waitUntil((async () => {
  const message = event.data.json()
  const pages = await clients.matchAll({ type: 'window', includeUncontrolled: true })
  // The user is looking at this thread or chat right now.
  const thread = encodeURIComponent(message.thread)
  if (pages.some(page => page.focused && page.url.includes(thread))) return
  await registration.showNotification(message.title, {
    body: message.body, tag: message.thread, renotify: true, data: message.url,
  })
})()))

addEventListener('notificationclick', event => {
  event.notification.close()
  event.waitUntil((async () => {
    const url = event.notification.data
    const app = new URL(url, location.origin).pathname
    const pages = await clients.matchAll({ type: 'window', includeUncontrolled: true })
    const page = pages.find(page => new URL(page.url).pathname.startsWith(app))
    if (!page) return clients.openWindow(url)
    await page.focus()
    page.postMessage({ type: 'dar-open', url })
  })())
})
