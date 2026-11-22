/** The stages a Smart Brain image job can honestly be shown in. */
export type SmartBrainImageStage = "idle" | "submitting" | "queued" | "running" | "completed" | "failed";

/** Maps a real job status to the stage the panel may display. An unknown status
 *  is treated as running, never as completed. */
export const stageForJobStatus = (status: string | null | undefined): SmartBrainImageStage => {
  switch ((status ?? "").toLowerCase()) {
    case "queued":
      return "queued";
    case "running":
      return "running";
    case "completed":
      return "completed";
    case "failed":
    case "cancelled":
    case "canceled":
      return "failed";
    default:
      return "running";
  }
};

/** A submission is allowed only when nothing is in flight and no job is still
 *  being worked on, so one prompt can never create two jobs. */
export const canSubmitSmartBrainImage = (
  prompt: string,
  submitting: boolean,
  stage: SmartBrainImageStage,
): boolean =>
  prompt.trim().length > 0 &&
  !submitting &&
  stage !== "submitting" &&
  stage !== "queued" &&
  stage !== "running";

export const smartBrainStageLabel = (stage: SmartBrainImageStage): string => {
  switch (stage) {
    case "submitting":
      return "Submitting…";
    case "queued":
      return "Queued";
    case "running":
      return "Generating…";
    case "completed":
      return "Completed";
    case "failed":
      return "Failed";
    default:
      return "Idle";
  }
};
