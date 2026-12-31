import { derived, get, readonly, writable } from 'svelte/store';
import { initialState, reduceStudio, type StudioAction } from './reducer';
import { selectUiState } from './selectors';

export function createStudioStore() {
  const internal = writable(initialState());
  const state = readonly(internal);
  return {
    state,
    view: derived(state, selectUiState),
    get snapshot() { return get(state); },
    dispatch(action: StudioAction) { internal.update(state => reduceStudio(state, action)); },
  };
}
