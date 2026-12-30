import { createRouter, createWebHistory, type RouteLocationNormalized, type RouterHistory } from 'vue-router'
import AccountView from './views/AccountView.vue'
import DeviceView from './views/DeviceView.vue'
import DevicesView from './views/DevicesView.vue'
import LoggedOutView from './views/LoggedOutView.vue'
import LoginView from './views/LoginView.vue'
import NotFoundView from './views/NotFoundView.vue'
import OverviewView from './views/OverviewView.vue'
import PathDetailView from './views/PathDetailView.vue'
import PathsView from './views/PathsView.vue'

export const routes = [
  { path: '/', name: 'overview', component: OverviewView },
  { path: '/devices', name: 'devices', component: DevicesView },
  { path: '/devices/:id(\\d+)', name: 'device', component: DeviceView, props: (route: RouteLocationNormalized) => ({ id: Number(route.params.id) }) },
  { path: '/paths', name: 'paths', component: PathsView },
  { path: '/paths/:hash', name: 'path', component: PathDetailView, props: true },
  { path: '/account', name: 'account', component: AccountView },
  { path: '/login', name: 'login', component: LoginView, meta: { public: true } },
  { path: '/logged-out', name: 'logged-out', component: LoggedOutView, meta: { public: true } },
  { path: '/:rest(.*)*', name: 'not-found', component: NotFoundView },
]

export const createAppRouter = (history: RouterHistory = createWebHistory('/')) =>
  createRouter({ history, routes })
