import { createServer } from 'vite'

// 只在测试服务器注入模拟宿主，不进入正式构建。
export async function preview(port = 0) {
  const server = await createServer({
    cacheDir: '../node_modules/.vite-about-updates',
    server: { host: '127.0.0.1', port, strictPort: port !== 0, open: false },
    plugins: [
      {
        name: 'about-updates-test',
        transformIndexHtml: {
          order: 'pre',
          handler(html, ctx) {
            if (!ctx.path.includes('/windows/settings/')) return html
            return html.replace(
              'src="./main.tsx"></script>',
              `>
import {mockIPC} from '@tauri-apps/api/mocks'
import {emit} from '@tauri-apps/api/event'
import {useSettingsStore} from '/stores/settings.ts'
const params=new URLSearchParams(location.search)
const settings={...useSettingsStore.getState().settings,language:params.get('lang')||'zh-CN',theme:params.get('theme')||'light'}
const release={currentVersion:'0.1.3',latestVersion:'0.2.0',status:'available',canAutoInstall:!params.has('manual'),releaseUrl:'https://github.com/xinqisong/orava/releases/tag/v0.2.0',publishedAt:'2026-12-19T02:00:00Z',releaseNotes:'支持一键升级与重启。\\nImproved keyboard navigation.\\n<img src=x onerror=alert(1)>\\n'+'Long release note '.repeat(45),assetSizeBytes:12582912}
const mock=window.updates={deviceName:'Initial',syncChanged(name){mock.deviceName=name;return emit('sync_changed')},mode:params.get('state')||'current',checks:0,requested:params.has('tray'),settings,
tray(){ mock.requested=true;return emit('update_changed') },
progress(phase){return emit('update_progress',{phase,downloadedBytes:phase==='downloading'?6291456:12582912,totalBytes:12582912})}}
mockIPC(async (cmd,args)=>{
 switch(cmd){
  case 'app_info':return {name:'Orava',version:'0.1.3',isDev:false,aboutSupportAvailable:true}
  case 'settings_get':return {...settings}
  case 'settings_patch':Object.assign(settings,args.patch);return {...settings}
  case 'sync_status':return {enabled:true,transportReady:true,devices:[],localDirectAddrs:[],localDeviceId:'abcdef0123456789abcdef0123456789',deviceName:mock.deviceName,onlineCount:0}
  case 'mailbox_status':return {enabled:false,configured:false,state:'disabled',pendingOpsCount:0,circuitBroken:false}
  case 'storage_stats':return {count:0,totalBytes:0,dataDir:''}
  case 'update_snapshot':{
   const requested=mock.requested;mock.requested=false
   return {requested,available:params.has('cached')?release:null,error:null,progress:params.has('resume')?{phase:'downloading',downloadedBytes:6291456,totalBytes:12582912}:null}
  }
  case 'update_check':
   mock.checks++
   if(mock.mode==='wait')await new Promise(resolve=>mock.resolve=resolve)
   if(mock.mode==='404')return {status:'error',errorCode:'update_not_found_or_private'}
   return mock.mode==='current'?{status:'up_to_date'}:release
  case 'update_open_release_page':mock.opened=args.url;return null
  case 'update_download_and_install':
   mock.version=args.expectedVersion
   await mock.progress('downloading')
   return new Promise((resolve,reject)=>mock.reject=reject)
 }
},{shouldMockEvents:true})
await import('/windows/settings/main.tsx')
</script>`,
            )
          },
        },
      },
    ],
  })
  await server.listen()
  return server
}
