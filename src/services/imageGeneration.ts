import { invoke } from "@tauri-apps/api/core";
import type {
  CreateImageGenerationJobInput,
  CreateImageGenerationJobResult,
  ImageCheckpointInfo,
  ImageGenerationRequest,
  ImageGenerationResult,
  ImageProviderConfig,
  JobInfo,
  ProviderView,
} from "../types/core";

export const getImageProviderConfig = (): Promise<ImageProviderConfig> =>
  invoke<ImageProviderConfig>("get_image_provider_config");

export const saveImageProviderConfig = (config: ImageProviderConfig): Promise<ImageProviderConfig> =>
  invoke<ImageProviderConfig>("save_image_provider_config", { config });

export const listImageGenerationProviders = (): Promise<ProviderView[]> =>
  invoke<ProviderView[]>("list_image_generation_providers");

/** The checkpoints the local A1111 can load — the Image Generator quick
 * switch list. Fails when the engine is offline; callers degrade to the
 * preset chips. */
export const listImageCheckpoints = (): Promise<ImageCheckpointInfo[]> =>
  invoke<ImageCheckpointInfo[]>("list_image_checkpoints");

export const createImageGenerationJob = (input: CreateImageGenerationJobInput): Promise<CreateImageGenerationJobResult> =>
  invoke<CreateImageGenerationJobResult>("create_image_generation_job", { input });

export const getImageGenerationResult = (jobId: string): Promise<ImageGenerationResult> =>
  invoke<ImageGenerationResult>("get_image_generation_result", { jobId });

export const validateImageGenerationRequest = (request: ImageGenerationRequest): string[] => {
  const errors: string[] = [];
  const promptLength = request.prompt.trim().length;
  if (request.schemaVersion !== 1) errors.push("Request schema version must be 1.");
  if (promptLength < 1 || request.prompt.length > 2000) errors.push("Prompt must contain 1 to 2000 characters.");
  if (request.negativePrompt !== null && request.negativePrompt.length > 2000) errors.push("Negative prompt must not exceed 2000 characters.");
  if (!Number.isInteger(request.width) || request.width < 256 || request.width > 1024 || request.width % 64 !== 0) errors.push("Width must be 256 to 1024 pixels and divisible by 64.");
  if (!Number.isInteger(request.height) || request.height < 256 || request.height > 1024 || request.height % 64 !== 0) errors.push("Height must be 256 to 1024 pixels and divisible by 64.");
  if (Number.isFinite(request.width) && Number.isFinite(request.height) && Number.isFinite(request.outputCount) && request.width * request.height * request.outputCount > 2 * 1024 * 1024) errors.push("Total generated pixels must not exceed 2,097,152.");
  if (request.seed !== null && (!Number.isSafeInteger(request.seed) || request.seed < 0)) errors.push("Seed must be a nonnegative whole number or random.");
  if (!Number.isInteger(request.steps) || request.steps < 1 || request.steps > 50) errors.push("Steps must be between 1 and 50.");
  if (!Number.isFinite(request.guidance) || request.guidance < 1 || request.guidance > 20) errors.push("Guidance must be between 1 and 20.");
  if (!Number.isInteger(request.outputCount) || request.outputCount < 1 || request.outputCount > 2) errors.push("Output count must be 1 or 2.");
  return errors;
};

export const validateImageProviderConfig = (config: ImageProviderConfig): string[] => {
  const errors: string[] = [];
  if (config.schemaVersion !== 1) errors.push("Provider schema version must be 1.");
  if (config.providerId !== "local.a1111") errors.push("Provider must be local.a1111.");
  try {
    const url = new URL(config.baseUrl);
    const loopback = url.hostname === "127.0.0.1" || url.hostname === "[::1]";
    const rootOnly = (url.pathname === "/" || url.pathname === "") && !url.search && !url.hash;
    if (url.protocol !== "http:" || !loopback || !url.port || url.username || url.password || !rootOnly) errors.push("Base URL must use numeric loopback HTTP (127.0.0.1 or ::1), an explicit port, and no path, query, fragment, or credentials.");
  } catch {
    errors.push("Base URL must be a valid HTTP loopback address.");
  }
  if (!Number.isInteger(config.timeoutSeconds) || config.timeoutSeconds < 1 || config.timeoutSeconds > 300) errors.push("Timeout must be a whole number from 1 to 300 seconds.");
  return errors;
};

/** Is this provider's engine answering right now? */
const engineAnswered = (provider: ProviderView): boolean =>
  provider.health.state === "healthy" || provider.health.state === "degraded";

/** Installed-but-idle local engine: shown as IDLE, starts on the first job.
 *
 *  `demandStart` is set by the backend from real install discovery, so this is
 *  not a guess and never rewrites health — the engine genuinely is not
 *  answering, it just will once a job asks for it. */
export const isDemandStartIdle = (provider: ProviderView | undefined): boolean =>
  provider !== undefined && provider.demandStart === true && !engineAnswered(provider);

export const isUsableImageProvider = (provider: ProviderView): boolean =>
  provider.manifest.enabled
  && provider.manifest.nature === "real"
  && provider.manifest.classification === "local"
  && provider.manifest.executionMode === "localHttp"
  && provider.manifest.capabilities.includes("text_to_image")
  // An idle installed engine is selectable: its job starts it on demand.
  && (engineAnswered(provider) || provider.demandStart === true)
  && (provider.fit.status === "compatible" || provider.fit.status === "compatible_with_warning");

export const usableImageProviders = (providers: ProviderView[]): ProviderView[] => providers.filter(isUsableImageProvider);

/** The Image Generator picker's options: every usable local engine, plus the
 *  cloud provider when a key can actually route to it. Local stays first so
 *  the local-first default survives a configured Gemini key. */
export const selectableImageProviders = (
  providers: ProviderView[],
  options: { keyAvailable?: boolean } = {},
): ProviderView[] => {
  const local = usableImageProviders(providers);
  const cloud = cloudImageFallback(providers, options);
  return cloud ? [...local, cloud] : local;
};

/** Why one provider cannot take a chat image job, or null when it can.
 *  Each sentence names the provider and the actual blocker, so the chat can
 *  say what is wrong instead of falling back to a hardcoded id. */
export const imageProviderBlocker = (provider: ProviderView): string | null => {
  const { manifest, health, fit } = provider;
  if (!manifest.enabled) return `${manifest.displayName} is disabled`;
  if (manifest.nature !== "real") return `${manifest.displayName} is a mock provider, not a real image model`;
  // Remote providers are a fallback the backend owns, not a chat selection:
  // cloud.gemini covers a job the local engine cannot take.
  if (manifest.classification !== "local") return `${manifest.displayName} is a remote provider — it only covers a job the local engine cannot take`;
  if (manifest.executionMode !== "localHttp") return `${manifest.displayName} runs as ${manifest.executionMode}, not a local HTTP engine`;
  if (!manifest.capabilities.includes("text_to_image")) {
    return `${manifest.displayName} cannot generate images (capabilities: ${manifest.capabilities.join(", ") || "none"})`;
  }
  // An installed engine that is merely idle can take the job — starting it is
  // this app's job, not a blocker the user has to clear first.
  if (!engineAnswered(provider) && provider.demandStart !== true) {
    return `${manifest.displayName} is ${health.state}${health.detail ? ` (${health.detail})` : ""}`;
  }
  if (fit.status === "incompatible") {
    return `${manifest.displayName} does not fit this machine${fit.reasonCodes.length ? ` (${fit.reasonCodes.join(", ")})` : ""}`;
  }
  return null;
};

/** The cloud image provider the backend routes to when no local engine can
 *  take a job (`cloud.gemini`), or null when there is none.
 *
 *  The backend decides on the configured API key, not on a health probe: the
 *  row is registered disabled/unknown and only ever marked healthy by a cloud
 *  job that already ran. Gating on health here would make the question
 *  unreachable and leave the switch silent, so `keyAvailable` is the real
 *  signal and health is only a fallback for a row a probe did enable. */
export const cloudImageFallback = (
  providers: ProviderView[],
  options: { keyAvailable?: boolean } = {},
): ProviderView | null =>
  providers.find(
    (provider) =>
      provider.manifest.nature === "real"
      && provider.manifest.classification !== "local"
      && provider.manifest.capabilities.includes("text_to_image")
      && (options.keyAvailable === true
        || (provider.manifest.enabled && provider.health.state === "healthy")),
  ) ?? null;

/** The confirmation a chat image job needs before it leaves the machine, or
 *  null when it does not.
 *
 *  A chat has no provider picker, so a job is created without a provider id and
 *  the backend routes it: the local engine when it is healthy, cloud.gemini
 *  when it is not. That switch spends a different quota on a different machine,
 *  so it is asked about rather than made quietly. An explicitly picked provider
 *  never reaches this path — the Image Generator waits for its own readiness
 *  instead. */
export const cloudSwitchPrompt = (
  providers: ProviderView[],
  options: { keyAvailable?: boolean } = {},
): { question: string; reason: string; providerName: string } | null => {
  if (chatImageProvider(providers).providerId) return null;
  const cloud = cloudImageFallback(providers, options);
  if (!cloud) return null;
  const local = providers.find(({ manifest }) => manifest.classification === "local");
  const reason = (local && imageProviderBlocker(local))
    ?? "The local image engine is not ready.";
  return {
    question:
      `${reason}\n\nGenerate this image with ${cloud.manifest.displayName} in the cloud instead? `
      + "It runs on the provider's servers with your API key and uses that provider's quota.",
    reason,
    providerName: cloud.manifest.displayName,
  };
};

/** Which provider a chat image job runs on, and why not when none can.
 *
 *  The registry decides — the first usable provider, the same rule the Image
 *  Generator's picker defaults to — rather than a hardcoded `local.a1111`, so a
 *  user whose selected engine is a different local provider (or a cloud one,
 *  when the chat is allowed to use it) actually gets it. */
export const chatImageProvider = (
  providers: ProviderView[],
): { providerId: string | null; reason: string | null } => {
  const chosen = usableImageProviders(providers)[0];
  if (chosen) return { providerId: chosen.manifest.providerId, reason: null };
  if (providers.length === 0) {
    return {
      providerId: null,
      reason:
        "The chat cannot generate an image: no image provider is installed. Add one on the Providers page first.",
    };
  }
  const blockers = providers
    .map(imageProviderBlocker)
    .filter((blocker): blocker is string => blocker !== null);
  return {
    providerId: null,
    reason: `The chat cannot generate an image right now: ${blockers.join("; ") || "no image provider is usable"}. Fix it on the Providers page, then resend.`,
  };
};

export const imageProviderWarnings = (provider: ProviderView): string[] => {
  const warnings: string[] = [];
  if (provider.health.state === "degraded") warnings.push(provider.health.detail || "Provider health is degraded.");
  if (provider.fit.status === "compatible_with_warning") warnings.push("This machine is compatible with warnings.");
  return warnings;
};

export const canCancelImageGenerationJob = (job: JobInfo | null): boolean =>
  job !== null && (job.status === "queued" || job.status === "running") && !job.cancellationRequested;

export const shouldPollImageGenerationJob = (job: JobInfo | null): boolean =>
  job !== null && (job.status === "queued" || job.status === "running");

export const completedAssetIds = (result: ImageGenerationResult): string[] =>
  result.status === "completed" ? result.assetIds.filter((assetId) => assetId.trim().length > 0) : [];

/** Best-of-N variant to surface in the selector: the gate-passing one when
 * the backend named it, else the first candidate. */
export const initialVariant = (
  result: ImageGenerationResult,
  assetIds: string[],
): string | null => {
  if (assetIds.length === 0) return null;
  return result.selectedAssetId && assetIds.includes(result.selectedAssetId)
    ? result.selectedAssetId
    : assetIds[0];
};

export const presentImageGenerationError = (error: unknown): string => {
  if (error instanceof Error) return error.message;
  if (typeof error === "string" && error.trim()) return error;
  return "The image generation operation could not be completed.";
};
