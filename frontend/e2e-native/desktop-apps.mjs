import assert from 'node:assert/strict'
import fs from 'node:fs/promises'
import path from 'node:path'
import {spawn,execFile} from 'node:child_process'
import {promisify} from 'node:util'
import {NativeUi} from './ui.mjs'
import {fixtureLauncher} from './desktop.mjs'
import {trackChild,checkPorts,waitDriver,ownedNativeDriverPid,captureCandidate,assertCandidateAlive,teardown,stopDriver} from './lifecycle.mjs'
const exec=promisify(execFile)

export function desktopApplications({repo,plan,local,env,candidate,tools,report,persist}) {
  let peerUsed=false,nautilusUsed=false
  return {
    async withPeer(action) {
      assert.equal(peerUsed,false,'Only one explicitly owned peer session');peerUsed=true
      const evidence={role:'browsey-peer',status:'RUNNING'};(report.desktop.applications??=[]).push(evidence);await persist()
      const log=await fs.open(path.join(local.run,'artifacts/peer-driver.log'),'wx',0o600)
      let driver,browser,nativeDriver,owner
      try {
        await checkPorts([4446,4447])
        driver=spawn(tools.driver,['--port','4446','--native-host','127.0.0.1','--native-port','4447','--native-driver',tools.webkit],{env,cwd:local.files,stdio:['ignore',log.fd,log.fd]});trackChild(driver)
        await waitDriver(driver,{probe:signal=>fetch('http://127.0.0.1:4446/status',{signal}),listening:async()=>{
          const pid=await ownedNativeDriverPid(driver,await fs.realpath(tools.webkit),4446,4447)
          if(!pid)return false
          nativeDriver=await captureCandidate(pid,{executable:await fs.realpath(tools.webkit),dataHome:env.XDG_DATA_HOME,runId:plan.runId,role:'native-driver'});return true
        }})
        const {remote}=await import('webdriverio')
        browser=await remote({hostname:'127.0.0.1',port:4446,logLevel:'silent',connectionRetryCount:0,connectionRetryTimeout:60_000,capabilities:{'tauri:options':fixtureLauncher(repo,local.run,candidate)}})
        const peer=new NativeUi(browser,plan.targets.map(t=>t.files));peer.desktop={repo,plan,local,env,candidate}
        const status=await peer.handshake(plan.runId)
        owner=await captureCandidate(status.pid,{executable:candidate,dataHome:env.XDG_DATA_HOME,runId:plan.runId});evidence.identity=owner
        await assertCandidateAlive(owner);await action(peer,evidence);await assertCandidateAlive(owner)
        evidence.status='PASS'
      } finally {
        evidence.teardown=await teardown({browser,driver,nativeDriver,candidate:owner});await log.close();await persist()
        assert.equal(evidence.teardown.status,'PASS','Owned peer teardown must be proven')
      }
    },
    async withNautilus(destination,action) {
      assert.equal(nautilusUsed,false,'Only one approved external file manager fixture window');nautilusUsed=true
      let program='/usr/bin/nautilus'
      try {await fs.access(program)} catch {program='/usr/bin/folio'}
      const isNautilus=program==='/usr/bin/nautilus'
      const evidence={role:'nautilus-fixture',application:program,status:'RUNNING',backend:'x11',receiverPolicy:isNautilus?'external-process-copy-only':'external-process-folio-drop'};(report.desktop.applications??=[]).push(evidence);await persist()
      if(isNautilus) {
        const reply=await exec('/usr/bin/gdbus',['call','--session','--dest','org.freedesktop.DBus','--object-path','/org/freedesktop/DBus','--method','org.freedesktop.DBus.NameHasOwner','org.gnome.Nautilus'],{env,timeout:3000})
        assert.equal(reply.stdout.trim(),'(false,)','Never attach to an existing Nautilus')
      } else {
        const folioConfigDir=path.join(env.XDG_CONFIG_HOME,'folio')
        await fs.mkdir(folioConfigDir,{recursive:true,mode:0o700})
        await fs.writeFile(path.join(folioConfigDir,'folio.conf'),'[General]\nviewMode=list\nzoom=1\n',{mode:0o600})
      }
      const launcher=fixtureLauncher(repo,local.run,program,isNautilus?['--new-window',destination]:[destination]),log=await fs.open(path.join(local.run,'artifacts/nautilus.log'),'wx',0o600)
      const appEnv=isNautilus?{...env,GTK_A11Y:'atspi',GSK_RENDERER:'cairo'}:{...env,QT_QPA_PLATFORM:'xcb',QT_QUICK_BACKEND:'software',LIBGL_ALWAYS_SOFTWARE:'1'}
      const process=spawn(launcher.application,launcher.args,{env:appEnv,cwd:local.files,stdio:['ignore',log.fd,log.fd]});trackChild(process)
      let owner
      try {
        // Inspect only this exact spawned process and its direct namespace child.
        const executable=await fs.realpath(program),deadline=Date.now()+15_000
        while(Date.now()<deadline&&!owner) {
          const children=(await fs.readFile(`/proc/${process.pid}/task/${process.pid}/children`,'utf8')).trim().split(/\s+/).filter(Boolean).map(Number)
          assert.ok(children.length<=4,'Unexpected fixture process tree')
          for(const pid of [process.pid,...children])try {
            if(await fs.readlink(`/proc/${pid}/exe`)!==executable)continue
            owner=await captureCandidate(pid,{executable,dataHome:env.XDG_DATA_HOME,runId:plan.runId,role:'nautilus-fixture'});break
          } catch(error) {if(!['ENOENT','ESRCH'].includes(error.code))throw error}
          if(!owner)await new Promise(r=>setTimeout(r,100))
        }
        assert.ok(owner,'External file manager identity must be captured before control');evidence.identity=owner
        await assertCandidateAlive(owner);await action(owner,evidence);await assertCandidateAlive(owner);evidence.status='PASS'
      } finally {
        evidence.teardown=await teardown({candidate:owner});await stopDriver(process);await log.close();await persist()
        assert.equal(evidence.teardown.status,'PASS','Owned external file manager teardown must be proven')
      }
    },
  }
}
