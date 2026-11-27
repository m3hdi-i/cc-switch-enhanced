import { useEffect } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { listen } from "@tauri-apps/api/event";
import {
  HEADROOM_STATUS_EVENT,
  headroomApi,
  type HeadroomInfo,
} from "@/lib/api/headroom";

export const HEADROOM_INFO_KEY = ["headroom", "info"] as const;

/** Headroom status, binary and config; refetched whenever the status event fires. */
export function useHeadroomInfo() {
  const queryClient = useQueryClient();
  useEffect(() => {
    let unlisten: (() => void) | undefined;
    let disposed = false;
    void listen(HEADROOM_STATUS_EVENT, () => {
      void queryClient.invalidateQueries({ queryKey: HEADROOM_INFO_KEY });
    }).then((fn) => {
      if (disposed) fn();
      else unlisten = fn;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [queryClient]);

  return useQuery<HeadroomInfo>({
    queryKey: HEADROOM_INFO_KEY,
    queryFn: headroomApi.info,
  });
}

/** In-memory counters for the current run; polled every 5 s while running. */
export function useHeadroomStats(running: boolean) {
  return useQuery({
    queryKey: ["headroom", "stats"],
    queryFn: headroomApi.stats,
    enabled: running,
    refetchInterval: running ? 5000 : false,
  });
}
