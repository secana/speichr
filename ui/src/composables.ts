import { onMounted, ref, type Ref } from 'vue'

export interface Resource<T> {
  data: Ref<T | null>
  error: Ref<string | null>
  loading: Ref<boolean>
  reload: () => Promise<void>
}

/** Loads on mount; `reload` retries, for example after an error. */
export function useResource<T>(load: () => Promise<T>): Resource<T> {
  const data = ref<T | null>(null) as Ref<T | null>
  const error = ref<string | null>(null)
  const loading = ref(true)

  async function reload() {
    loading.value = true
    error.value = null
    try {
      data.value = await load()
    } catch (cause) {
      error.value = cause instanceof Error ? cause.message : String(cause)
    } finally {
      loading.value = false
    }
  }

  onMounted(reload)
  return { data, error, loading, reload }
}
