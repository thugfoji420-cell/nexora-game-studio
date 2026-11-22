import { invoke } from "@tauri-apps/api/core";

/**
 * What `create_image_from_smart_brain` returns: the method the router actually
 * chose, why, and the real job record the image pipeline created.
 */
export interface SmartBrainImageJob<Job = unknown> {
  methodId: string;
  reason: string;
  job: Job;
  compatibility?: unknown;
}

export interface SmartBrainImageInput<Request> {
  prompt: string;
  request: Request;
  policy?: unknown;
}

/**
 * Executes a Smart Brain image request through the existing image job pipeline.
 *
 * The backend routes the prompt, refuses anything that is not a free image
 * method, and creates the job with `create_image_generation_job`; a thrown error
 * carries the router's own blocker text, so callers must surface it verbatim
 * rather than reporting success.
 */
export const createImageFromSmartBrain = <Request, Job = unknown>(
  input: SmartBrainImageInput<Request>,
): Promise<SmartBrainImageJob<Job>> =>
  invoke<SmartBrainImageJob<Job>>("create_image_from_smart_brain", {
    prompt: input.prompt,
    request: input.request,
    policy: input.policy ?? null,
  });
