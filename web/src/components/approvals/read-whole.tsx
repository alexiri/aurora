import Link from "next/link";

import { Button } from "@/components/ui/button";
import { wsRoutes } from "@/lib/routes";

/**
 * (P6-CARD-4, D-551) Where a card cannot show the text a request proposes, there is no Allow: this link opens the
 * approval where all of it is shown, to read and decide there.
 */
export function ReadWholeLink({ org, ws, id, size }: { org: string; ws: string; id: string; size?: "sm" }) {
  return (
    <Button asChild variant="outline" size={size} className={size ? undefined : "min-h-11 sm:min-h-10"}>
      <Link href={wsRoutes(org, ws).approvals({ focus: id })}>Read it all to decide</Link>
    </Button>
  );
}
