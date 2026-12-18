const icons = {
  mic:"M9 5a3 3 0 0 1 6 0v6a3 3 0 0 1-6 0zM5 10v1a7 7 0 0 0 14 0v-1M12 18v4",
  send: "M12 19V5m-7 7 7-7 7 7",
  menu: "M5 12h.01M12 12h.01M19 12h.01",
  close:"m6 6 12 12M18 6 6 18", stop: "M6 6h12v12H6z",
  exit:"M12 3v9M6 5.6a9 9 0 1 0 12 0",
  pen:"m4 16 12-12q2-2 4 0t0 4L8 20l-5 1zM14 6l4 4",
  oval:"M3 12a9 7 0 1 0 18 0 9 7 0 1 0-18 0",
  box:"M4 5h16v14H4z", arrow:"M5 19 19 5M8 5h11v11",
  highlight:"m6 13 10-10 5 5-10 10ZM8 15l-4 4h6l1-1M3 21h18",
  text:"M5 8V5h14v3m-7-3v14m-4 0h8",
  undo:"M4 10h11a5 5 0 0 1 0 10H9M9 5l-5 5 5 5",
  check:"m5 12 5 5L20 7", hide:"m6 14 6-6 6 6",
  bin:"M3 6h18m-15 0 1 14h10l1-14m-9 0V3h6v3m-5 4v6m4-6v6",
  pin:"M8 4h8M9 4l-1 7-3 3h14l-3-3-1-7m-3 10v7",
  drag:"M9 5h.1M15 5h.1M9 12h.1M15 12h.1M9 19h.1M15 19h.1",
  message:"M4 5h16v12H9l-5 4zM8 9h8m-8 4h5",
};
export type IconName = keyof typeof icons;
export function Icon({name, size = 17}:{name: IconName;size?:number}) {
  return <svg width={size} height={size} viewBox="0 0 24 24" aria-hidden="true" fill={name==="stop"?"currentColor":"none"}
    stroke="currentColor" strokeWidth={["menu","drag"].includes(name)?3.6:1.85} strokeLinecap="round" strokeLinejoin="round">
    <path d={icons[name]}/>
  </svg>;
}
