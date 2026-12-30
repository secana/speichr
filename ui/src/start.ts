import { createApp } from 'vue'
import type { RouterHistory } from 'vue-router'
import App from './App.vue'
import { createAppRouter } from './router'

/**
 * Mounts the app on `target` once its first route is known: App reads it to decide whether it
 * needs the session. Installing the router starts the first navigation, so it comes before the wait.
 */
export async function startApp(target: Element | string, history?: RouterHistory) {
  const router = createAppRouter(history)
  const app = createApp(App).use(router)
  await router.isReady().catch((error: unknown) => console.error('the first navigation failed', error))
  app.mount(target)
  return app
}
