import { Notice } from "@/components/ui/notice";

import { WHO_DECIDES } from "./words";

/** An organization's pages show the instance's status and cannot change it (C-1274). */
export function WhoDecides() {
  return (
    <Notice tone="accent" role="status" aria-label="Who decides the status">
      {WHO_DECIDES}
    </Notice>
  );
}
