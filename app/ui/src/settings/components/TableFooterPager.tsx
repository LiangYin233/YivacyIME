import ArrowBackOutlinedIcon from "@mui/icons-material/ArrowBackOutlined";
import ArrowForwardOutlinedIcon from "@mui/icons-material/ArrowForwardOutlined";

type TableFooterPagerProps = {
  title: string;
  pageIndex: number;
  pageCount: number;
  disabled: boolean;
  setPageIndex: (pageIndex: number) => void;
};

export function TableFooterPager({ title, pageIndex, pageCount, disabled, setPageIndex }: TableFooterPagerProps) {
  return (
    <div className="table-toolbar table-footer">
      <span className="metric-muted">第 {pageCount ? pageIndex + 1 : 0} / {pageCount} 页</span>
      <div className="button-row">
        <button className="pager-button" aria-label={`上一页：${title}`} disabled={disabled || pageIndex === 0} onClick={() => setPageIndex(pageIndex - 1)}>
          <ArrowBackOutlinedIcon fontSize="small" />
        </button>
        <button className="pager-button" aria-label={`下一页：${title}`} disabled={disabled || pageIndex + 1 >= pageCount} onClick={() => setPageIndex(pageIndex + 1)}>
          <ArrowForwardOutlinedIcon fontSize="small" />
        </button>
      </div>
    </div>
  );
}
