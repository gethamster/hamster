import { request } from './api';
import type { PreviewLinks } from './variables';

export type DockerMode = 'automatic' | 'always' | 'off';
export type SandboxSize = 'small' | 'standard' | 'large' | 'extra-large';
export type DeliverySettings = {
  projectId: string;
  docker: DockerMode;
  size: SandboxSize;
  largestSize: SandboxSize;
  /** The sizes this installation offers, smallest first. */
  sizes: { value: SandboxSize; label: string; shape: string }[];
  /** False when the installation offers one size: there is nothing to choose. */
  chooseSize: boolean;
  dockerModes: { value: DockerMode; label: string; description: string }[];
  billed: boolean;
  /** On a billed installation: each offered size's dollars an hour without and with Docker
   * (`team_work/sandbox_prices.rs`), whether sandbox time is charged yet, and whether these
   * are the account site's current prices. */
  prices?: {
    charging: boolean;
    pricesCurrent: boolean;
    version: number;
    sizes: { size: SandboxSize; withoutDockerUsdHour: number; withDockerUsdHour: number }[];
  };
  applies: string;
  previewLinks: PreviewLinks;
};
export type DeliveryChange = Partial<Pick<DeliverySettings, 'docker' | 'size' | 'largestSize'>> & { previewLinks?: boolean };

const path = (org: string, project: string) => `/api/v1/admin/organizations/${org}/projects/${project}/delivery-settings`;
export const loadDeliverySettings = (org: string, project: string, signal?: AbortSignal) =>
  request<DeliverySettings>(path(org, project), { signal });
export const saveDeliverySettings = (org: string, project: string, change: DeliveryChange) =>
  request<DeliverySettings>(path(org, project), { method: 'PUT', body: JSON.stringify(change) });
