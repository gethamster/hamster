import { useState } from 'react'
import { ArrowDown, ArrowUpRight, Check, Circle, CircleDot, Layers2, Search, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Badge } from '@/components/ui/badge'
import { Separator } from '@/components/ui/separator'
import { threads, filterThreads, selectedThread } from './threads.mjs'

type Thread = typeof threads[number]
const filters = ['All', 'Needs you', 'Working', 'Done']
function StateIcon({ state }: { state: string }) {
 const Icon = state === 'Done' ? Check : state === 'Needs you' ? CircleDot : Circle
 return <Icon size={16} strokeWidth={1.6} aria-hidden="true" />
}
function ThreadDetail({ thread }: { thread: Thread }) {
 return <article className="thread-detail" aria-label={`Thread: ${thread.title}`}>
  <div className="detail-meta"><span>{thread.project}</span><span className="meta-slash">/</span><span>{thread.id}</span><Badge variant="outline" className="ml-auto gap-1.5 font-normal"><StateIcon state={thread.state}/>{thread.state}</Badge></div>
  <h2>{thread.title}</h2><p className="thread-goal">{thread.goal}</p>
  <section className="current-work" aria-label="Current work"><div className="eyebrow"><span className="current-dot"/> Where it is now</div><h3>{thread.stage}</h3><p>{thread.now}</p><Separator className="my-5"/><div className="next-label"><ArrowUpRight size={15}/> Next step</div><p className="next-copy">{thread.next}</p></section>
  <div className="activity-heading"><h3>Thread activity</h3><span>Latest first <ArrowDown size={12}/></span></div>
  <ol className="timeline">{thread.events.map(([time,title,description],index) => <li key={title}><span className={`timeline-dot ${index === 0 ? 'latest' : ''}`}/><div className="event-title"><h4>{title}</h4><time>{time}</time></div><p>{description}</p></li>)}</ol>
  <div className="detail-footer"><span>With {thread.owner}</span><span>Updated {thread.age === 'Yesterday' ? 'yesterday' : `${thread.age} ago`}</span></div>
 </article>
}
export default function App() {
 const [query,setQuery] = useState('')
 const [filter,setFilter] = useState('All')
 const [selected,setSelected] = useState(threads[0].id)
 const visible = filterThreads(threads,filter,query)
 const thread = selectedThread(visible, selected)
 return <div className="app-shell">
  <header className="app-header"><a href="/" className="wordmark" aria-label="System threads"><Layers2 size={20} strokeWidth={1.65}/>System</a><span className="header-slash">/</span><span className="header-page">Threads</span><Badge variant="secondary" className="demo-badge">Demo</Badge><span className="demo-note">Illustrative data</span></header>
  <main className="workspace"><aside className="thread-sidebar" aria-label="Threads">
   <div className="list-heading"><h1>Threads</h1><span>{threads.length}</span></div><p className="list-description">The work, and where it stands.</p>
   <div className="search-wrap"><Search size={15} aria-hidden="true"/><Input aria-label="Search threads" placeholder="Search threads…" value={query} onChange={event => setQuery(event.target.value)} className="pl-9 pr-9"/>{query && <Button variant="ghost" size="icon" className="clear-search" aria-label="Clear search" onClick={() => setQuery('')}><X size={13}/></Button>}</div>
   <div className="filter-row" aria-label="Filter threads">{filters.map(item => <Button key={item} size="sm" variant={item === filter ? 'secondary' : 'ghost'} aria-pressed={item === filter} onClick={() => setFilter(item)}>{item}</Button>)}</div>
   <div className="thread-list" aria-label="Matching threads">{visible.map((item: Thread) => <button key={item.id} className={`thread-row ${thread?.id === item.id ? 'selected' : ''}`} aria-current={thread?.id === item.id ? 'true' : undefined} onClick={() => setSelected(item.id)}><div className="row-top"><span>{item.project}</span><time>{item.age}</time></div><div className="row-title"><h2>{item.title}</h2></div><p>{item.summary}</p><div className="row-stage"><StateIcon state={item.state}/><span>{item.stage}</span></div></button>)}{!visible.length && <div className="empty-list"><Search size={22}/><h2>No matching threads</h2><p>Try another search or filter.</p><Button size="sm" variant="outline" onClick={() => {setQuery('');setFilter('All')}}>Reset filters</Button></div>}</div>
   <div className="sidebar-footer"><span className="footer-dot"/> A preview of your work in one place.</div>
  </aside><section className="detail-pane">{thread ? <ThreadDetail key={thread.id} thread={thread}/> : <div className="empty-detail"><Layers2 size={28} strokeWidth={1.25}/><p>Your threads will appear here.</p></div>}</section></main>
 </div>
}
