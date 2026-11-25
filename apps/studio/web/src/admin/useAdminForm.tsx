import { useId, useState } from 'react';
import type { Mutate } from './admin-types';

/** Keep a rejected or uncertain mutation with the form that submitted it. */
export function useAdminForm(mutate: Mutate) {
  const [error, setError] = useState('');
  const id = useId();
  const submit: Mutate = (path, body, options) => {
    setError('');
    return mutate(path, body, { ...options, onFormError: setError });
  };
  return {
    submit,
    clear: () => setError(''),
    describedBy: error ? id : undefined,
    feedback: <p id={id} role="alert" hidden={!error} className="text-sm text-destructive">{error}</p>,
  };
}
